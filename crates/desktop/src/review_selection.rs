//! All selected cases remain visible through confirmation, even when filtered.
use super::*;

pub(super) fn verified_all(p: &Value, observed: &BTreeSet<String>) -> bool {
    !list(p, "verify").is_empty()
        && list(p, "verify")
            .iter()
            .all(|v| v.as_str().is_some_and(|v| observed.contains(v)))
}

pub(super) fn decision_label(row: &Value, choice: &str) -> &'static str {
    if row["kind"] == "duplicate" && choice == "independent" {
        "Keep both blocks"
    } else {
        action_label(choice)
    }
}

pub(super) fn proposal(row: &Value, decision: &str) -> Option<Value> {
    let proof = row["proofs"][decision].as_str()?;
    if !row["blocked"].is_null() || proof.is_empty() {
        return None;
    }
    let mut p = json!({"id":row["id"],"decision":decision,"issued":row["issued"],"proof":proof});
    if row["standalone"] == true {
        for key in ["standalone", "from", "days", "case"] {
            p[key] = row[key].clone();
        }
    }
    Some(p)
}

pub(super) fn selectable(row: &Value) -> bool {
    matches!(field(row, "kind"), "" | "hold")
        && row["decision"].is_null()
        && row["blocked"].is_null()
        && row["proofs"]["original"].is_string()
}

pub(super) fn valid_selection(rows: &[Value], selection: &BTreeSet<String>, p: &Value) -> bool {
    let selected = list(p, "selected");
    (2..=12).contains(&selected.len())
        && selection.len() == selected.len()
        && selection.iter().all(|id| {
            rows.iter()
                .find(|r| r["id"] == *id && selectable(r))
                .and_then(|r| proposal(r, field(p, "decision")))
                .is_some_and(|choice| selected.contains(&choice))
        })
}

fn union_minutes(mut spans: Vec<(i64, i64)>) -> i64 {
    spans.sort_unstable();
    let mut through = i64::MIN;
    let mut total = 0;
    for (start, end) in spans {
        if end > through && end > start {
            total += end - start.max(through);
            through = end;
        }
    }
    (total + 59) / 60
}

#[derive(Default, Debug, PartialEq)]
pub(super) struct Risk {
    pub decisions: usize,
    pub calendars: usize,
    pub unique: i64,
    pub total: i64,
    pub unverified: usize,
}

pub(super) fn risk<'a>(rows: impl Iterator<Item = &'a Value>) -> Risk {
    let mut risk = Risk::default();
    let mut spans = BTreeMap::<&str, Vec<_>>::new();
    for row in rows.filter(|r| r["kind"] != "historical") {
        risk.decisions += 1;
        let mut incomplete = !row["blocked"].is_null() || !row["gap_minutes"].is_number();
        for dest in list(row, "destinations") {
            let account = dest["destination"]
                .as_str()
                .unwrap_or_else(|| field(dest, "calendar"));
            for pair in list(dest, "intervals") {
                let parse = |v: &Value| {
                    v.as_str()
                        .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
                        .map(|t| t.timestamp())
                };
                if let (Some(a), Some(b)) = (parse(&pair[0]), parse(&pair[1]))
                    && a < b
                    && !account.is_empty()
                {
                    spans.entry(account).or_default().push((a, b));
                } else {
                    incomplete = true;
                }
            }
        }
        risk.unverified += usize::from(incomplete);
    }
    risk.calendars = spans.len();
    risk.unique = union_minutes(spans.values().flatten().copied().collect());
    risk.total = spans.into_values().map(union_minutes).sum();
    risk
}

impl Inbox {
    pub(super) fn submit(&mut self, ui: &Ui, worker: &mut Worker, preview: Value) {
        if self.incomplete() {
            self.notice = "Refresh the calendars and review this choice again.".into();
            return;
        }
        if self.sample || self.paired == (preview["standalone"] == true) || self.submitted {
            self.notice = "The calendar profile changed. Reopen this case.".into();
            return;
        }
        self.submitted = true;
        self.preview = None;
        self.bulk = None;
        if self.paired {
            Self::send(ui, worker, "classify", Some(preview));
        } else {
            worker.start(
                ui.ctx(),
                Job::PairedReview("classify".into()),
                "Checking current calendar coverage",
                words(&["resolve"]),
                Some(Zeroizing::new(preview.to_string())),
            );
        }
    }

    pub(super) fn select_panel(&mut self, ui: &mut Ui, worker: &mut Worker, locked: bool) -> bool {
        let summary = risk(self.rows.iter().filter(|r| !self.answered(r)));
        if summary.decisions > 0 && !self.incomplete() {
            ui.strong(format!(
                "{} decisions · {} calendars with gaps",
                summary.decisions, summary.calendars
            ));
            ui.label(format!(
                "{} min at risk · {} min across destinations",
                summary.unique, summary.total
            ));
            if summary.unverified > 0 {
                muted(
                    ui,
                    format!(
                        "{} need a complete read. Times shown are last known.",
                        summary.unverified
                    ),
                );
            }
        }
        if self.sample || self.selection.is_empty() {
            return false;
        }
        let picked: Vec<_> = self
            .rows
            .iter()
            .filter(|r| self.selection.contains(field(r, "id")))
            .collect();
        if let Some(p) = self.bulk.clone() {
            ui.strong(format!(
                "{} · {} reservations",
                action_label(field(&p, "decision")),
                picked.len()
            ));
            ui.label("Only the listed occurrences. Preserve the originals and all invitations.");
            for row in picked {
                view::card().show(ui,|ui|{
                    ui.strong(format!("{} · {}",field(row,"title"),field(row,"calendar")));
                    ui.label(when(row));
                    for d in list(row,"destinations"){
                        ui.label(format!("{} · {} min open",field(d,"calendar"),d["minutes"]));
                        for slot in list(d,"intervals"){
                            if let (Some(a),Some(b))=(slot[0].as_str(),slot[1].as_str()){
                                ui.label(super::super::range_label(a,b,false));
                            }
                        }
                        if p["decision"]=="original" && d["minutes"]!=0{
                            ui.label("Add private Busy only in these gaps. No guests, reminders or source details.");
                            muted(ui,format!("Creator · {} · Organizer · {} · Reader access unverified",
                                d["creator"].as_str().unwrap_or("Unverified"),d["organizer"].as_str().unwrap_or("Unverified")));
                        }else{
                            muted(ui,"No new block. Other appointments still apply.");
                        }
                    }
                });
            }
            if ui
                .add_enabled(
                    !locked && !self.submitted && valid_selection(&self.rows, &self.selection, &p),
                    egui::Button::new("Confirm selected reservations"),
                )
                .clicked()
            {
                self.submit(ui, worker, p);
            }
            if ui.button("Change selection").clicked() {
                self.bulk = None;
            }
            return true;
        }
        ui.strong(format!("{} reservations selected", picked.len()));
        if !self.query.is_empty() {
            muted(
                ui,
                "Preview includes selected reservations outside this filter.",
            );
        }
        ui.horizontal_wrapped(|ui| {
            for (action, label) in [
                ("original", "Preview protection"),
                ("local", "Preview keeping here"),
                ("copy", "Preview as copies"),
            ] {
                let Some(members) = picked
                    .iter()
                    .map(|r| proposal(r, action))
                    .collect::<Option<Vec<_>>>()
                else {
                    continue;
                };
                if ui
                    .add_enabled(
                        !locked && !self.submitted && (2..=12).contains(&members.len()),
                        egui::Button::new(label),
                    )
                    .clicked()
                {
                    let mut p =
                        json!({"decision":action,"issued":members[0]["issued"],"selected":members});
                    for key in ["standalone", "from", "days"] {
                        if !members[0][key].is_null() {
                            p[key] = members[0][key].clone();
                        }
                    }
                    self.bulk = Some(p);
                }
            }
            if ui.button("Clear selection").clicked() {
                self.selection.clear();
            }
        });
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_ui::Screen;

    fn reservation(id: &str) -> Value {
        json!({"id":id,"kind":"hold","title":"Reservation","calendar":"Work","issued":100,
        "start":"2027-03-16T15:00:00Z","end":"2027-03-16T15:30:00Z","gap_minutes":45,
        "proofs":{"original":format!("original-{id}"),"local":format!("local-{id}")},
        "destinations":[{"calendar":"Studio","minutes":15,"intervals":[["2027-03-16T15:15:00Z","2027-03-16T15:30:00Z"]]},
        {"calendar":"Family","minutes":30,"intervals":[["2027-03-16T15:00:00Z","2027-03-16T15:30:00Z"]]}]})
    }
    #[test]
    fn selected_preview_is_exact_and_invalidated_on_changed_coverage() {
        let mut inbox = Inbox {
            paired: true,
            ..Inbox::default()
        };
        let mut data = json!({"items":[reservation("a"),reservation("b"),reservation("c")]});
        inbox.ingest_queue(&data, &[]);
        let counted = risk(inbox.rows.iter());
        assert_eq!(
            (
                counted.decisions,
                counted.calendars,
                counted.unique,
                counted.total
            ),
            (3, 2, 30, 45)
        );
        inbox.selection.extend(["a".to_owned(), "c".to_owned()]);
        let mut screen = Screen::new();
        for click in [None, Some("Preview protection"), None] {
            screen.frame(click, |ui, worker| {
                inbox.select_panel(ui, worker, false);
            });
        }
        assert!(screen.has("Family"));
        assert!(screen.has("Confirm selected reservations"));
        assert!(screen.worker.last_args.is_none());
        let selected = list(inbox.bulk.as_ref().unwrap(), "selected");
        assert_eq!(selected.len(), 2);
        assert!(selected.iter().all(|a| a["id"] != "b"));
        data["items"][2]["proofs"]["original"] = json!("changed");
        inbox.ingest_queue(&data, &[]);
        assert!(inbox.selection.is_empty() && inbox.bulk.is_none());
        assert!(screen.worker.last_args.is_none());
    }
    #[test]
    fn changed_hold_and_redundant_removal_have_distinct_previews() {
        for (kind, choice, label, expected) in [
            (
                "changed",
                "replace",
                "Protect uncovered time",
                "different block",
            ),
            (
                "duplicate",
                "retire",
                "Remove redundant Busy block",
                "Keep Busy keep",
            ),
        ] {
            let mut row = reservation("test");
            row["kind"] = json!(kind);
            row["proofs"] = json!({(choice):"fresh"});
            row["survivor"] = json!("keep");
            row["candidate"] = json!("second");
            row["removal_verified"] = json!(true);
            let mut inbox = Inbox {
                paired: true,
                ..Default::default()
            };
            let mut screen = Screen::new();
            for click in [None, Some(label), None] {
                screen.frame(click, |ui, w| {
                    inbox.details(ui, w, &row, &[], false);
                });
            }
            assert!(screen.has(expected));
            assert!(screen.worker.last_args.is_none());
            screen.frame(Some("Confirm decision"), |ui, w| {
                inbox.details(ui, w, &row, &[], false);
            });
            assert_eq!(
                screen.worker.last_args,
                Some(words(&["paired-settings", "classify"]))
            );
        }
    }
}
