//! Native paired settings. Changing a checkbox edits a draft only.
use crate::client::{Job, Worker, words};
use crate::view::{card, field, muted, primary};
use eframe::egui::{self, Ui};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use zeroize::Zeroizing;

#[derive(Default)]
pub struct Editor {
    pub review: Review,
    loaded: bool,
    addresses: Vec<String>,
    directions: BTreeSet<[String; 2]>,
    protected: BTreeSet<String>,
    next: String,
    preview: Option<Value>,
    proposal: Option<String>,
    mine: bool,
    native: bool,
    notice: String,
    error: bool,
}

impl Editor {
    fn value(&self) -> Value {
        json!({"calendars":self.addresses,"directions":self.directions,"protected":self.protected})
    }
    fn remove(&mut self, who: &str) {
        self.preview = None;
        self.addresses.retain(|a| a != who);
        self.directions.retain(|[s, d]| s != who && d != who);
        self.protected.remove(who);
    }
    fn add_calendar(&mut self, address: String) {
        // Suggest directions only for a new local draft. Never infer the
        // contents of a peer's proposal or add iCloud as a source.
        if self.proposal.is_none() {
            for other in &self.addresses {
                self.directions.insert([other.clone(), address.clone()]);
                self.directions.insert([address.clone(), other.clone()]);
            }
        }
        self.addresses.push(address);
        self.preview = None;
        self.next.clear();
    }
    pub fn accept(&mut self, reply: Result<Value, String>) {
        self.preview = None;
        self.error = reply.is_err();
        let value = match reply {
            Ok(v) => v,
            Err(e) => {
                self.notice = e;
                return;
            }
        };
        if let Some(settings) = value.get("settings") {
            let chosen = value.get("suggested").unwrap_or(settings);
            let Ok((addresses, directions, protected)) = parse(chosen) else {
                self.error = true;
                self.notice = "Unable to read the active calendar choices.".into();
                self.loaded = false;
                return;
            };
            self.addresses = addresses;
            self.directions = directions;
            self.protected = protected;
            self.native = value["native"] == true;
            self.proposal = value["approval"].as_str().map(String::from);
            self.mine = value["mine"] == true;
            self.loaded = true;
            self.notice = if self.mine {
                "Awaiting review on the other Mac. Current sync continues.".into()
            } else if value["unknown"].as_u64().is_some_and(|n| n > 0) {
                "The proposal includes a new account. Enter the same address and choose the proposed directions here. The preview will check the match.".into()
            } else if self.proposal.is_some() {
                "Review the other Mac’s proposed changes below. The current settings remain active."
                    .into()
            } else {
                "".into()
            };
        } else if value.get("active").is_some() || value["cancelled"] == true {
            self.loaded = false;
            self.proposal = None;
            self.notice=if value["cancelled"]==true{"Proposal cancelled. Current settings kept."}
                else if value["active"]==true{"Both Macs approved. The next scheduled check will use these directions."}
                else {"Saved for review. Open Sync health on the other Mac and review within 30 minutes. The existing directions keep running."}.into();
        } else if value.get("impact").is_some() {
            self.notice.clear();
            self.preview = Some(value);
        } else if value.get("primaries").is_some() {
            self.notice =
                "Calendar connection verified. Review the directions before enabling sync.".into()
        }
    }
    fn send(ui: &Ui, worker: &mut Worker, action: &str, input: Option<Value>) {
        worker.start(
            ui.ctx(),
            Job::PairedSettings,
            "Checking settings on this Mac",
            words(&["paired-settings", action]),
            input.map(|v| Zeroizing::new(v.to_string())),
        );
    }
    pub fn show(&mut self, ui: &mut Ui, worker: &mut Worker) {
        self.review.show(ui, worker);
        card().show(ui,|ui|{
            ui.set_min_width(ui.available_width());
            ui.heading("Calendar settings");
            muted(ui,"Private Busy blocks only. Each arrow goes from the original calendar to the one that shows Busy.");
            let waiting=worker.pending.contains_key(&Job::PairedSettings);
            ui.add_enabled_ui(!waiting,|ui|{
                ui.horizontal_wrapped(|ui|{
                    if ui.button(if self.loaded {"Reload settings"} else {"Manage paired calendars"}).clicked(){
                        Self::send(ui,worker,"show",None)
                    }
                    if let Some(proof)=&self.proposal && ui.button("Cancel proposed changes").clicked(){
                        Self::send(ui,worker,"cancel",Some(json!({"approval":proof})));
                    }
                    if self.loaded && ui.button("Close settings").clicked(){
                        *self=Self::default()
                    }
                });
                if !self.notice.is_empty(){
                    if self.error {ui.colored_label(ui.visuals().error_fg_color,&self.notice);}
                    else {ui.label(&self.notice);}
                }
                if !self.loaded{return}
                ui.add_enabled_ui(!self.mine,|ui|self.form(ui,worker));
            });
            if waiting{ui.spinner();}
        });
    }
    fn draft_calendars(&self) -> impl Iterator<Item = &str> {
        let cloud = self.directions.iter().any(|[_, to]| to == "icloud");
        self.addresses
            .iter()
            .map(String::as_str)
            .chain(cloud.then_some("icloud"))
    }
    // A healthy outbound route says nothing about the reverse direction.
    // Count only direct inputs. A reserved copy must never become a source.
    fn incoming(&self, destination: &str) -> String {
        let selected: BTreeSet<_> = self
            .directions
            .iter()
            .filter(|[_, to]| to == destination)
            .map(|[from, _]| from.as_str())
            .collect();
        let mut possible = 0;
        let mut missing = Vec::new();
        for source in self.draft_calendars() {
            if source == destination {
                continue;
            }
            possible += 1;
            if source == "icloud" || !selected.contains(source) {
                missing.push(if source == "icloud" { "iCloud" } else { source });
            }
        }
        let label = if destination == "icloud" {
            "iCloud"
        } else {
            destination
        };
        let count = possible - missing.len();
        let unit = if possible == 1 {
            "calendar"
        } else {
            "calendars"
        };
        let mut line = format!("{label} · Busy from {count} of {possible} other {unit}");
        if !missing.is_empty() {
            line.push_str(". No incoming sync from ");
            line.push_str(&missing.join(", "));
        }
        line
    }
    fn form(&mut self, ui: &mut Ui, worker: &mut Worker) {
        let before = self.value();
        let mut remove = None;
        ui.add_space(6.);
        muted(
            ui,
            "New Google calendars start with two-way availability in this draft. Clear a direction for one-way sync. Paired iCloud can only receive Busy blocks.",
        );
        for address in &self.addresses {
            ui.push_id(address, |ui| {
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    ui.strong(address);
                    if ui
                        .button("Remove")
                        .on_hover_text("Remove from the draft and keep existing blocks")
                        .clicked()
                    {
                        remove = Some(address.clone())
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("Show Busy on");
                    for to in self.addresses.iter().map(String::as_str).chain(["icloud"]) {
                        if address == to {
                            continue;
                        }
                        let pair = [address.clone(), to.to_owned()];
                        let mut on = self.directions.contains(&pair);
                        if ui
                            .checkbox(&mut on, if to == "icloud" { "iCloud" } else { to })
                            .changed()
                        {
                            if on {
                                self.directions.insert(pair);
                            } else {
                                self.directions.remove(&pair);
                            }
                        }
                    }
                });
                let mut protect = self.protected.contains(address);
                if ui
                    .checkbox(&mut protect, "Keep approved reservations on this calendar")
                    .changed()
                {
                    if protect {
                        self.protected.insert(address.clone());
                    } else {
                        self.protected.remove(address);
                    }
                }
            });
        }
        if let Some(address) = remove {
            self.remove(&address)
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.next)
                    .hint_text("Google primary address")
                    .desired_width(244.),
            );
            let next = self.next.trim().to_lowercase();
            let valid = next.contains('@') && !self.addresses.contains(&next);
            if self.native
                && ui
                    .add_enabled(valid, egui::Button::new("Sign in to Google"))
                    .clicked()
            {
                Self::send(ui, worker, "sign-in", Some(json!({"calendar":next})));
            }
            if ui
                .add_enabled(valid, egui::Button::new("Add calendar"))
                .clicked()
            {
                self.add_calendar(next);
            }
        });
        if !self.native {
            muted(
                ui,
                "Use an account already authorized in this Mac’s Google connector.",
            );
        }
        muted(
            ui,
            "Removing a calendar stops its routes and keeps existing events. Review on both Macs before anything changes.",
        );
        if self.value() != before {
            self.preview = None;
        }
        if self.draft_calendars().nth(1).is_some() {
            ui.separator();
            ui.strong("If you check just one calendar");
            muted(
                ui,
                "These counts use the calendars in this draft. Check Sync health for the last completed run.",
            );
            for destination in self.draft_calendars() {
                ui.label(self.incoming(destination));
            }
            ui.add_space(6.);
        }
        if let Some(preview) = &self.preview {
            let data = &preview["impact"];
            ui.strong(format!(
                "{} directions · {} new private blocks · {} deletions",
                data["directions"], data["additions"], data["deletions"]
            ));
            let accepting = preview["accept"] == true;
            let label = if accepting {
                "Approve on this Mac and activate"
            } else {
                "Send to the other Mac for review"
            };
            if primary(ui, label, true) {
                Self::send(
                    ui,
                    worker,
                    "approve",
                    Some(
                        json!({"settings":self.value(),"approval":field(preview,"approval"),"accept":accepting}),
                    ),
                )
            }
        } else if primary(ui, "Preview changes", true) {
            Self::send(
                ui,
                worker,
                "preview",
                Some(json!({"settings":self.value()})),
            )
        }
    }
}

type Choices = (Vec<String>, BTreeSet<[String; 2]>, BTreeSet<String>);
fn parse(v: &Value) -> Result<Choices, serde_json::Error> {
    serde_json::from_value(json!([v["calendars"], v["directions"], v["protected"]]))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_unused_icloud_destination_does_not_count_as_a_missing_calendar() {
        let mut panel = Editor::default();
        panel.add_calendar("one".into());
        panel.add_calendar("two".into());
        assert_eq!(
            panel.incoming("one"),
            "one · Busy from 1 of 1 other calendar"
        );
        assert_eq!(panel.draft_calendars().collect::<Vec<_>>(), ["one", "two"]);
        panel.directions.insert(["one".into(), "icloud".into()]);
        assert_eq!(panel.draft_calendars().count(), 3);
        panel.remove("one");
        assert_eq!(panel.draft_calendars().collect::<Vec<_>>(), ["two"]);
    }

    #[test]
    fn seven_healthy_directions_do_not_imply_complete_availability() {
        let mut panel = Editor::default();
        for name in ["one", "two", "three"] {
            panel.add_calendar(name.into());
        }
        panel.directions.insert(["one".into(), "icloud".into()]);
        let original = panel.value();
        assert_eq!(panel.directions.len(), 7);
        panel.accept(Ok(json!({"settings": original})));
        let mut screen = crate::test_ui::Screen::new();
        screen.frame(None, |ui, worker| panel.show(ui, worker));
        assert!(screen.has("If you check just one calendar"));
        for name in ["one", "two", "three"] {
            assert!(screen.has(&format!(
                "{name} · Busy from 2 of 3 other calendars. No incoming sync from iCloud"
            )));
        }
        assert!(
            screen
                .has("iCloud · Busy from 1 of 3 other calendars. No incoming sync from two, three")
        );
        assert_eq!(panel.value(), original);
        assert!(screen.worker.last_args.is_none());
    }

    #[test]
    fn a_draft_counts_each_direction_independently_and_never_forwards_copies() {
        let mut panel = Editor::default();
        panel.accept(Ok(json!({"settings":{
            "calendars":["one","two"],
            "directions":[["one","two"],["two","icloud"]],
            "protected":["one"]
        }})));
        assert_eq!(
            panel.incoming("one"),
            "one · Busy from 0 of 2 other calendars. No incoming sync from two, iCloud"
        );
        assert_eq!(
            panel.incoming("icloud"),
            "iCloud · Busy from 1 of 2 other calendars. No incoming sync from one"
        );
        panel.directions.insert(["one".into(), "icloud".into()]);
        assert_eq!(
            panel.incoming("icloud"),
            "iCloud · Busy from 2 of 2 other calendars"
        );
        panel.remove("two");
        assert_eq!(
            panel.incoming("icloud"),
            "iCloud · Busy from 1 of 1 other calendar"
        );
        assert_eq!(
            panel.incoming("one"),
            "one · Busy from 0 of 1 other calendar. No incoming sync from iCloud"
        );
    }

    #[test]
    fn two_way_suggestions_only_affect_new_pairs_in_a_local_draft() {
        let mut panel = Editor::default();
        let original = json!({"calendars":["one","two"],"directions":[["one","icloud"],["one","two"]],"protected":["two"]});
        panel.accept(Ok(json!({"settings":original})));
        assert_eq!(panel.value(), original);
        panel.add_calendar("three".into());
        assert_eq!(panel.directions.len(), 6);
        for other in ["one", "two"] {
            assert!(panel.directions.contains(&[other.into(), "three".into()]));
            assert!(panel.directions.contains(&["three".into(), other.into()]));
        }
        assert!(panel.directions.remove(&["three".into(), "one".into()]));
        assert!(panel.directions.contains(&["one".into(), "three".into()]));
        panel.remove("three");
        assert_eq!(panel.value(), original);
        panel.accept(Ok(
            json!({"settings":original,"approval":"peer","unknown":1}),
        ));
        panel.add_calendar("three".into());
        assert_eq!(panel.value()["directions"], original["directions"]);
        assert!(panel.preview.is_none());
    }

    #[test]
    fn native_editor_requires_a_read_before_preview_and_an_exact_review_before_activation() {
        let mut panel = Editor::default();
        let mut screen = crate::test_ui::Screen::new();
        screen.frame(None, |ui, worker| panel.show(ui, worker));
        assert!(screen.has("Manage paired calendars"));
        assert!(!screen.has("Preview changes"));
        panel.accept(Ok(json!({"settings":{"calendars":["one","two"],"directions":[["one","two"]],"protected":[]}})));
        screen.frame(None, |ui, worker| panel.show(ui, worker));
        assert!(screen.has("Preview changes"));
        assert!(!screen.has("Approve on this Mac"));
        panel.accept(Ok(json!({"accept":true,"approval":"digest","impact":{"directions":1,"additions":3,"deletions":0}})));
        screen.frame(None, |ui, worker| panel.show(ui, worker));
        assert!(screen.has("Approve on this Mac and activate"));
        screen.frame(Some("Approve on this Mac and activate"), |ui, worker| {
            panel.show(ui, worker)
        });
        assert_eq!(
            screen.worker.last_args,
            Some(words(&["paired-settings", "approve"]))
        );
    }
    #[test]
    fn paired_review_exposes_gaps_and_requires_confirmation_for_a_hold() {
        let mut review = Review::default();
        let mut screen = crate::test_ui::Screen::new();
        review.accept("review",Ok(json!({"items":[{
            "id":"imaginary","proofs":{"original":"invented"},"issued":100,"title":"Hold","calendar":"One","reason":"Unconfirmed reservation","start":"2027-03-16T15:00:00Z","end":"2027-03-16T15:30:00Z",
            "gap_minutes":30,"gaps":[{"calendar":"Two","minutes":30,"intervals":[["2027-03-16T15:00:00Z","2027-03-16T15:30:00Z"]]}]
        }],"coexistence":1,"paused":false,"history":[],"errors":[],"verified":[],"checked_at":"2027-03-16T14:00:00Z"})));
        screen.frame(None, |ui, w| review.show(ui, w));
        assert!(screen.has("Two · 30 min"));
        assert!(screen.has("Another service"));
        assert!(screen.has("My reservation"));
        assert!(!screen.has("Confirm"));
        screen.frame(Some("My reservation"), |ui, w| review.show(ui, w));
        assert!(screen.has("Confirm"));
        assert!(screen.worker.last_args.is_none());
        screen.frame(Some("Confirm"), |ui, w| review.show(ui, w));
        assert_eq!(
            screen.worker.last_args,
            Some(words(&["paired-settings", "classify"]))
        );
    }

    #[test]
    fn damaged_settings_reply_clears_confirmation_and_explains_recovery() {
        let mut review = Review {
            report: Some(json!({})),
            choice: Some(("id".into(), "local".into(), "Confirm".into())),
            ..Default::default()
        };
        review.refresh_evidence(Ok(json!({"items":[]})));
        assert!(review.report.is_none() && review.choice.is_none());
        let mut screen = crate::test_ui::Screen::new();
        screen.frame(None, |ui, w| review.show(ui, w));
        assert!(screen.has("Incomplete calendar results"));
        assert!(!screen.has("0 reservations"));
        screen.frame(Some("Check reservations"), |ui, w| review.show(ui, w));
        assert_eq!(
            screen.worker.last_args,
            Some(words(&["paired-settings", "review"]))
        );
    }

    #[test]
    fn paired_review_distinguishes_missing_blocks_from_ambiguous_holds() {
        let rows = choices(&json!({"kind":"missing"}));
        assert_eq!(
            rows.iter().map(|x| x.0).collect::<Vec<_>>(),
            ["restore", "suppress"]
        );
        let mut review = Review::default();
        let mut screen = crate::test_ui::Screen::new();
        review.accept("preview-batch",Ok(json!({"items":[{"action":"create","calendar":"Example","start":"2027-03-16T15:00:00Z","end":"2027-03-16T15:30:00Z"}],"approval":"test","count":2})));
        screen.frame(None, |ui, w| review.show(ui, w));
        assert!(!screen.has("Approve this list once"));
        review.batch.as_mut().unwrap()["count"] = json!(1);
        screen.frame(None, |ui, w| review.show(ui, w));
        assert!(screen.has("Approve this list once"));
    }

    #[test]
    fn edit_invalidates_review_and_drops_only_incident_arrows() {
        let mut e = Editor::default();
        e.accept(Ok(json!({"settings":{"calendars":["a","b","c","d"],
            "directions":[["a","b"],["b","a"],["c","d"],["a","icloud"]],"protected":["b","c"]}})));
        e.accept(Ok(json!({"impact":{},"approval":"value"})));
        assert!(e.preview.is_some());
        e.remove("b");
        assert!(e.preview.is_none());
        assert_eq!(
            e.value(),
            json!({"calendars":["a","c","d"],"directions":[["a","icloud"],["c","d"]],"protected":["c"]})
        );
    }
}

#[derive(Default)]
pub struct Review {
    report: Option<Value>,
    batch: Option<Value>,
    choice: Option<(String, String, String)>,
    notice: String,
}

fn choices(row: &Value) -> &'static [(&'static str, &'static str, &'static str)] {
    if row["kind"] == "missing" {
        &[
            (
                "restore",
                "Restore busy time",
                "Restore the missing block at the next verified check",
            ),
            (
                "suppress",
                "Leave unblocked",
                "Keep this occurrence unblocked on the affected calendar",
            ),
        ]
    } else {
        &[
            (
                "original",
                "My reservation",
                "Protect this original on your active destinations",
            ),
            (
                "copy",
                "Copy of another event",
                "Exclude this copy from other calendars",
            ),
            ("local", "Keep only here", "Keep this entry local"),
            ("undo", "Undo decision", "Restore automatic review"),
        ]
    }
}

impl Review {
    pub fn refresh_evidence(&mut self, value: Result<Value, String>) {
        if self.report.is_some() {
            let _ = self.accept("review", value);
        }
    }
    pub fn accept(&mut self, action: &str, result: Result<Value, String>) -> bool {
        self.choice = None;
        self.batch = None;
        self.notice.clear();
        match result {
            Err(message) => {
                self.report = None;
                self.notice = message;
                false
            }
            Ok(v) if action == "review" && !crate::agenda::valid_review_snapshot(&v, true) => {
                self.report = None;
                self.notice =
                    "Incomplete calendar results. Check reservations again before deciding.".into();
                false
            }
            Ok(v) if action == "review" => {
                self.report = Some(v);
                false
            }
            Ok(v) if action == "preview-batch" => {
                self.batch = Some(v);
                false
            }
            Ok(v) => {
                self.report = None;
                self.notice = match action {
                    "classify" => "Decision saved. Check the next scheduled report for coverage.",
                    "pause-writes" if v["paused"] == true => {
                        "Writes paused. Review both Macs before resuming."
                    }
                    "pause-writes" => "Resume requested. Verify the next scheduled check.",
                    _ => "One reviewed change set approved. Check the next scheduled report.",
                }
                .into();
                true
            }
        }
    }
    fn send(ui: &Ui, worker: &mut Worker, action: &str, payload: Option<Value>) {
        worker.start(
            ui.ctx(),
            Job::PairedReview(action.into()),
            "Checking paired reservations",
            words(&["paired-settings", action]),
            payload.map(|v| Zeroizing::new(v.to_string())),
        );
    }
    fn show(&mut self, ui: &mut Ui, worker: &mut Worker) {
        let pending = worker
            .pending
            .keys()
            .any(|j| matches!(j, Job::PairedReview(_) | Job::PairedSettings));
        card().show(ui,|ui|{
            ui.set_min_width(ui.available_width());
            ui.heading("Review reservations");
            muted(ui,"An uncertain block stays busy where it was found. Decide which reservations need protection on other calendars.");
            ui.add_enabled_ui(!pending,|ui|{
                ui.horizontal_wrapped(|ui|{
                    if ui.button("Check reservations").clicked(){ Self::send(ui,worker,"review",None); }
                    if ui.button("Preview large changes").clicked(){ Self::send(ui,worker,"preview-batch",None); }
                });
                if !self.notice.is_empty(){ui.label(&self.notice);}
                if let Some(report)=&self.report{
                    let rows=crate::view::list(report,"items");
                    if report["coexistence"].as_u64().unwrap_or(0)>0 {
                        ui.colored_label(ui.visuals().warn_fg_color,"Another service may still be writing blocks. Review those rules before resuming. No external rules were changed.");
                    }
                    for error in crate::view::list(report,"errors"){
                        ui.colored_label(ui.visuals().error_fg_color,error.as_str().unwrap_or("Some coverage could not be verified."));
                    }
                    if let Some(minutes)=report["gap_minutes"].as_u64(){
                        ui.label(format!("{minutes} unprotected minutes across the affected directions"));
                    }
                    ui.horizontal_wrapped(|ui|{
                        ui.strong(format!("{} reservations",rows.len()));
                        if let Some(paused)=report["paused"].as_bool(){
                            let change=if paused{"Resume paired writes"}else{"Pause paired writes"};
                            if ui.button(change).clicked(){
                               self.choice=Some(("pause-writes".into(),(!paused).to_string(),format!("{change} on both Macs? Existing entries stay in place.")));
                            }
                        }
                    });
                    egui::ScrollArea::vertical().id_salt("review-list").max_height(280.).show(ui,|ui|{
                        for row in rows{
                            let id=field(row,"id");
                            ui.push_id(id, |ui|{
                                ui.separator();
                                let title=field(row,"title");
                                ui.strong(format!("{} · {}",title,field(row,"calendar")));
                                let when=crate::agenda::range_label(field(row,"start"),field(row,"end"),row["all_day"]==true);
                                ui.label(&when);
                                let gap=row["gap_minutes"].as_u64().map(|n|format!(" · {n} minutes unprotected")).unwrap_or_default();
                                muted(ui,format!("{}{gap}",field(row,"reason").replace('_'," ")));
                                for gap in crate::view::list(row,"gaps"){
                                    ui.label(format!("{} · {} min",field(gap,"calendar"),gap["minutes"]));
                                    for span in crate::view::list(gap,"intervals"){
                                        if let (Some(start),Some(end))=(span[0].as_str(),span[1].as_str()){
                                            muted(ui,crate::agenda::range_label(start,end,false));
                                        }
                                    }
                                }
                                if let Some(reason)=row["blocked"].as_str(){muted(ui,reason);}
                                if let Some(d)=row["decision"].as_str(){ui.label(format!("Current decision · {}",crate::view::human(d)));}
                                ui.horizontal_wrapped(|ui|{
                                    for &(decision,label,explain) in choices(row){
                                        if !crate::view::list(report,"errors").is_empty() || !row["proofs"][decision].is_string(){continue;}
                                        if decision=="undo" && !row["decision"].is_string(){continue;}
                                        if decision=="suppress" && row["decision"]=="suppress"{continue;}
                                        if ui.add_enabled(!id.is_empty(),egui::Button::new(label)).clicked(){
                                            self.choice=Some((id.into(),decision.into(),format!("{explain}?\n{title} · {when}")));
                                        }
                                    }
                                });
                            });
                        }
                    });
                }
                if let Some(batch)=&self.batch{
                    let rows=crate::view::list(batch,"items");
                    ui.strong(format!("{} proposed changes",rows.len()));
                    egui::ScrollArea::vertical().id_salt("batch-preview").max_height(220.).show(ui,|ui|{
                        for item in rows{
                            ui.label(format!("{} · {} · {}",crate::view::human(field(item,"action")),field(item,"calendar"),crate::agenda::range_label(field(item,"start"),field(item,"end"),item["all_day"]==true)));
                        }
                    });
                    if rows.len()>60{ui.label("Too many changes to approve together. Check account and direction choices.");}
                    if let Some(approval)=batch["approval"].as_str()
                      && !approval.is_empty() && (1..=60).contains(&rows.len()) && batch["count"]==rows.len()
                      && ui.button("Approve this list once").clicked(){
                        Self::send(ui,worker,"approve-batch",Some(json!({"approval":approval})));
                    }
                }
                if let Some((id,decision,explanation))=self.choice.clone(){
                    ui.separator();
                    ui.strong(explanation);
                    ui.horizontal(|ui|{
                        if ui.button("Confirm").clicked(){
                            if id=="pause-writes"{
                                Self::send(ui,worker,"pause-writes",Some(json!({"paused":decision=="true"})));
                            }else{
                                if let Some(row)=self.report.as_ref().and_then(|r| crate::view::list(r,"items").iter().find(|x|x["id"]==id)) {
                                    if let Some(proof)=row["proofs"][&decision].as_str(){
                                        Self::send(ui,worker,"classify",Some(json!({"id":id,"decision":decision,"issued":row["issued"],"proof":proof})));
                                    } else {
                                        self.notice="This check expired or coverage is uncertain. Refresh the reservation.".into();
                                    }
                                }
                            }
                        }
                        if ui.button("Cancel").clicked(){self.choice=None;}
                    });
                }
            });
            if pending{ui.spinner();}
        });
    }
}
