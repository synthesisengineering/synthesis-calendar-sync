//! Keep a short, memory-only horizon independent of the visible page. Never
//! refresh the editor, replay a failed permission check or advance a cursor.
use super::*;
use std::collections::BTreeSet;

const REFRESH: i64 = 240;
const TTL: i64 = 300;
type AlertKey = (String, String, String);
struct Alert {
    key: AlertKey,
    at: DateTime<Utc>,
    title: String,
    video: Option<String>,
}

struct Request {
    tag: Instant,
    started: DateTime<Utc>,
    source: Tz,
    first: NaiveDate,
    profile: String,
}

#[derive(Default)]
pub(super) struct Feed {
    pending: Option<Request>,
    observed: Option<(Instant, DateTime<Utc>)>,
    failed: bool,
    alerts: Vec<Alert>,
}

fn eligible(e: &Event) -> bool {
    !e.all_day
        && !e.standalone_copy
        && !needs_review(&e.review)
        && !e.declined
        && !e
            .response
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("declined"))
        && !matches!(e.status.as_deref(), Some("cancelled" | "canceled"))
        && !e.id.is_empty()
}

impl Feed {
    fn collect(&mut self, page: &Page, now: DateTime<Utc>) {
        let mut seen = BTreeSet::new();
        // Keep just enough to render the in-app strip until the next
        // refresh. No attendees, descriptions, edit handles or Review data.
        let mut alerts = Vec::new();
        for e in page.items.iter().filter(|e| eligible(e)) {
            let Some(start) = zones::instant(&e.start, chrono_tz::UTC) else {
                continue;
            };
            let at = start.to_utc();
            if at < now
                || at > now + chrono::Duration::seconds(3600 + TTL)
                || !zones::instant(&e.end, chrono_tz::UTC).is_some_and(|end| end > start)
            {
                continue;
            }
            let id = e
                .occurrence
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&e.id);
            let key = (
                e.endpoint.as_ref().unwrap_or(&e.calendar).clone(),
                id.to_string(),
                at.to_rfc3339(),
            );
            if seen.insert(key.clone()) {
                alerts.push(Alert {
                    key,
                    at,
                    title: e.title.clone(),
                    video: e.video.clone(),
                });
            }
        }
        alerts.sort_by_key(|a| a.at);
        *self = Feed {
            alerts,
            observed: Some((Instant::now(), now)),
            ..Default::default()
        };
    }

    fn age(&self, now: DateTime<Utc>) -> i64 {
        let Some((stamp, read)) = self.observed else {
            return i64::MAX;
        };
        let age = (now - read).num_seconds();
        if age < 0 {
            i64::MAX
        } else {
            age.max(stamp.elapsed().as_secs() as i64)
        }
    }
}

impl Daily {
    fn due_at(&self, at: DateTime<Utc>, now: DateTime<Tz>) -> bool {
        let [a, b] = self.quiet;
        let h = now.hour();
        let quiet = if a > b {
            h >= a || h < b
        } else {
            (a..b).contains(&h)
        };
        let left = at - now.to_utc();
        !quiet
            && !self.offline
            && (1..=60).contains(&self.minutes)
            && left >= chrono::Duration::zero()
            && left <= chrono::Duration::minutes(self.minutes)
    }

    #[cfg(test)]
    pub(super) fn due(&self, event: &Event, now: DateTime<Tz>) -> bool {
        eligible(event)
            && zones::instant(&event.start, now.timezone())
                .is_some_and(|at| self.due_at(at.to_utc(), now))
    }

    fn visible_reminders(&self, now: DateTime<Tz>) -> Vec<usize> {
        if self.reminders.failed || self.reminders.age(now.to_utc()) >= TTL {
            return vec![];
        }
        self.reminders
            .alerts
            .iter()
            .enumerate()
            .filter_map(|(i, alert)| {
                (self.due_at(alert.at, now)
                    && !self
                        .dismissed
                        .get(&alert.key)
                        .is_some_and(|t| *t > now.timestamp()))
                .then_some(i)
            })
            .collect()
    }

    fn alerts(&mut self, ui: &mut Ui, now: DateTime<Tz>, calendar: bool, indices: &[usize]) {
        for (index, &i) in indices.iter().enumerate() {
            let alert = &self.reminders.alerts[i];
            let time = alert
                .at
                .with_timezone(&now.timezone())
                .format("%-I:%M %p %Z")
                .to_string();
            let remaining = alert.at.timestamp() - now.timestamp();
            let countdown = match remaining {
                ..=0 => "Starting now".to_owned(),
                1..=59 => "In less than a minute".to_owned(),
                _ => format!("In {} min", (remaining + 59) / 60),
            };
            let caption = if calendar {
                alert.title.as_str()
            } else {
                "Upcoming event"
            };
            let mut label = format!("{caption} · {time}");
            if indices.len() > 1 {
                label.push_str(&format!(" · {} of {}", index + 1, indices.len()));
            }
            ui.push_id(&alert.key, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(format!("{countdown} · {label}"));
                    if calendar && let Some(url) = &alert.video {
                        calendar_ui::open_named(ui, "Join", url, true, &format!("Join · {label}"));
                    }
                    let action = |ui: &mut Ui, text: &str| {
                        let button = ui.small_button(text);
                        ui.ctx().accesskit_node_builder(button.id, |node| {
                            node.set_label(format!("{text} · {label}"))
                        });
                        button.clicked()
                    };
                    if let Some(minutes) =
                        [5, 1].into_iter().find(|minutes| remaining > minutes * 60)
                        && action(ui, &format!("Snooze {minutes} min"))
                    {
                        let seconds = minutes * 60;
                        self.dismissed
                            .insert(alert.key.clone(), now.timestamp() + seconds);
                        ui.ctx()
                            .request_repaint_after(Duration::from_secs(seconds as u64));
                    }
                    if action(ui, "Dismiss") {
                        self.dismissed
                            .insert(alert.key.clone(), alert.at.timestamp() + 1);
                    }
                });
            });
        }
    }
}

impl Agenda {
    fn alert_zone(&self) -> Tz {
        self.source_zone.unwrap_or(self.system)
    }

    pub(in crate::agenda) fn seed_reminders(&mut self, now: DateTime<Utc>) {
        if self.daily.minutes == 0
            || self.sample
            || self.daily.offline
            || self.daily.profile.is_none()
        {
            return;
        }
        if self.has_device_selection() && self.page.missing_receipts {
            self.daily.reminders = Feed {
                failed: true,
                ..Default::default()
            };
            return;
        }
        let zone = self.alert_zone();
        let (first, days) = self.read_range();
        let last = (now + chrono::Duration::seconds(3600 + TTL))
            .with_timezone(&zone)
            .date_naive();
        if first <= now.with_timezone(&zone).date_naive() && last < first + Days::new(days) {
            self.daily.reminders.collect(&self.page, now);
        }
    }

    fn request_upcoming(&mut self, ctx: &egui::Context, worker: &mut Worker, now: DateTime<Utc>) {
        if self.sample
            || self.daily.offline
            || self.daily.minutes == 0
            || !self.loaded
            || self.requested.is_empty()
            || self.error.is_some()
            || !self.page.errors.is_empty()
            || self.discovering
            || self.daily.reminders.failed
            || self.daily.reminders.pending.is_some()
            || self.daily.reminders.age(now) < REFRESH
            || !worker.pending.is_empty()
            || (self.paired && self.source_zone.is_none())
        {
            return;
        }
        let Some(profile) = self.daily.profile.clone() else {
            return;
        };
        let source = self.alert_zone();
        let first = now.with_timezone(&source).date_naive();
        let (args, input) = self.agenda_query(first, 2, None);
        let tag = Instant::now();
        self.daily.reminders.pending = Some(Request {
            tag,
            started: now,
            first,
            profile,
            source,
        });
        worker.start(
            ctx,
            Job::Reminders(tag),
            "Checking upcoming events",
            args,
            input,
        );
    }

    pub fn reminder_reply(
        &mut self,
        tag: Instant,
        reply: std::result::Result<Value, String>,
        now: DateTime<Utc>,
    ) {
        if self
            .daily
            .reminders
            .pending
            .as_ref()
            .is_none_or(|p| p.tag != tag)
        {
            return;
        }
        let request = self.daily.reminders.pending.take().unwrap();
        if self.sample
            || self.daily.offline
            || self.daily.minutes == 0
            || self.error.is_some()
            || !self.page.errors.is_empty()
            || self.daily.profile.as_ref() != Some(&request.profile)
            || self.alert_zone() != request.source
        {
            self.daily.invalidate_reminders();
            return;
        }
        let page = reply
            .ok()
            .filter(|v| {
                if v["days"] != 2
                    || request.started > now
                    || (now - request.started).num_seconds() > 90
                    || tag.elapsed().as_secs() > 90
                {
                    return false;
                }
                if !self.device_keys.is_empty() {
                    return self.matches_device_read(v, 2) && v["missing_receipts"] == false;
                }
                v["from"] == request.first.to_string()
                    && v["invented"] == false
                    && v["errors"].as_array().is_some_and(Vec::is_empty)
                    && (!self.paired || v["owner_zone"] == request.source.name())
            })
            .and_then(|v| serde_json::from_value::<Page>(v).ok())
            .filter(|p| {
                p.errors.is_empty()
                    && Daily::profile_for(p, self.paired, &self.device_keys) == self.daily.profile
            });
        if let Some(page) = page {
            self.daily.reminders.collect(&page, now);
        } else {
            self.daily.reminders = Feed {
                failed: true,
                ..Default::default()
            };
        }
    }

    pub fn reminder_bar(&mut self, ctx: &egui::Context, worker: &mut Worker, calendar: bool) {
        if self.sample
            || self.daily.offline
            || self.daily.minutes == 0
            || self.error.is_some()
            || !self.page.errors.is_empty()
            || self.daily.profile.is_none()
        {
            self.daily.invalidate_reminders();
            return;
        }
        ctx.request_repaint_after(Duration::from_secs(10));
        let now = Utc::now().with_timezone(&self.display_zone());
        self.daily.dismissed.retain(|_, end| *end > now.timestamp());
        if let Some(next) = self.daily.dismissed.values().min() {
            ctx.request_repaint_after(Duration::from_secs((*next - now.timestamp()) as u64));
        }
        self.request_upcoming(ctx, worker, now.to_utc());
        let indices = self.daily.visible_reminders(now);
        if !indices.is_empty() || self.daily.reminders.failed {
            egui::TopBottomPanel::top("calendar-reminders").show(ctx, |ui| {
                if self.daily.reminders.failed {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Upcoming events couldn’t be checked. Reminders are paused.");
                        if ui.button("Retry reminders").clicked() {
                            self.daily.invalidate_reminders();
                        }
                    });
                }
                egui::ScrollArea::vertical()
                    .id_salt("due-reminders")
                    .max_height(160.)
                    .show(ui, |ui| self.daily.alerts(ui, now, calendar, &indices));
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_ui::Screen;

    fn example() -> (Agenda, DateTime<Utc>, Value) {
        let zone = chrono_tz::America::New_York;
        let now: DateTime<Utc> = "2027-03-16T03:55:00Z".parse().unwrap();
        let row = json!({"calendar":"Team","id":"v1","occurrence":"one","title":"Mock standup",
            "start":"2027-03-16T04:05:00Z","end":"2027-03-16T04:35:00Z"});
        let mut rows = vec![row.clone(), row.clone()];
        for (k, v) in [
            ("declined", json!(true)),
            ("review", json!("unknown")),
            ("standalone_copy", json!(true)),
            ("status", json!("canceled")),
            ("all_day", json!(true)),
            ("response", json!("declined")),
        ] {
            let mut blocked = row.clone();
            blocked["occurrence"] = json!(k);
            blocked[k] = v;
            rows.push(blocked);
        }
        let page = json!({"owner_zone":zone.name(),"owner_accounts":["test@example.invalid"],"from":"2027-03-15","days":2,
            "items":rows,"errors":[],"invented":false});
        let mut app = Agenda {
            paired: true,
            system: zone,
            source_zone: Some(zone),
            loaded: true,
            anchor: NaiveDate::from_ymd_opt(2027, 7, 1).unwrap(),
            requested: "another-month".into(),
            mode: Mode::Month,
            ..Default::default()
        };
        app.page.owner_accounts = vec!["test@example.invalid".to_string()];
        app.daily.bind(&app.page, true, &[]);
        app.daily.quiet = [0, 0];
        app.daily.minutes = 15;
        (app, now, page)
    }

    #[test]
    fn unrelated_month_midnight_and_snooze_do_not_replace_the_draft_or_view() {
        let (mut app, now, mut page) = example();
        let mut screen = Screen::new();
        app.actions.sample_composition();
        let draft = app.actions.composition();
        app.seed_reminders(now);
        assert!(app.daily.reminders.observed.is_none());
        screen.frame(None, |ui, w| app.request_upcoming(ui.ctx(), w, now));
        assert_eq!(
            screen.worker.last_args,
            Some(words(&["paired-settings", "agenda"]))
        );
        let tag = app.daily.reminders.pending.as_ref().unwrap().tag;
        app.reminder_reply(tag, Ok(page.clone()), now);
        assert_eq!(app.daily.reminders.alerts.len(), 1);
        assert_eq!(app.requested, "another-month");
        assert!(app.page.items.is_empty());
        assert_eq!(app.actions.composition(), draft);
        let local = now.with_timezone(&app.system);
        let visible = app.daily.visible_reminders(local);
        assert_eq!(visible, vec![0]);
        for click in [None, Some("Snooze 5 min · Upcoming event · 12:05 AM EDT")] {
            screen.frame(click, |ui, _| app.daily.alerts(ui, local, false, &visible));
            assert!(screen.has("Upcoming event"));
            assert!(!screen.has("Mock standup"));
        }
        page["items"][0]["id"] = json!("updated-version");
        let after = now + chrono::Duration::minutes(4);
        app.daily
            .reminders
            .collect(&serde_json::from_value(page).unwrap(), after);
        assert!(
            app.daily
                .visible_reminders(after.with_timezone(&app.system))
                .is_empty()
        );
        let due = local + chrono::Duration::minutes(5);
        let again = app.daily.visible_reminders(due);
        assert_eq!(again.len(), 1);
        for click in [None, Some("Dismiss · Mock standup · 12:05 AM EDT")] {
            screen.frame(click, |ui, _| app.daily.alerts(ui, due, true, &again));
            assert!(screen.has("Mock standup"));
        }
        assert!(app.daily.visible_reminders(due).is_empty());
        assert_eq!(app.actions.composition(), draft);
    }

    #[test]
    fn reject_partial_foreign_failed_or_stale_reads_without_an_automatic_retry() {
        for cause in [
            "partial", "error", "identity", "date", "zone", "stale", "demo", "disabled", "offline",
        ] {
            let (mut app, now, mut v) = example();
            let mut screen = Screen::new();
            screen.frame(None, |ui, w| app.request_upcoming(ui.ctx(), w, now));
            let tag = app.daily.reminders.pending.as_ref().unwrap().tag;
            match cause {
                "partial" => v["errors"] = json!(["unavailable"]),
                "identity" => v["owner_accounts"] = json!(["other@example.invalid"]),
                "date" => v["from"] = json!("2027-03-14"),
                "zone" => v["owner_zone"] = json!("UTC"),
                "demo" => v["invented"] = json!(true),
                "disabled" => app.daily.minutes = 0,
                "offline" => app.daily.offline = true,
                _ => (),
            }
            let received = if cause == "stale" {
                now + chrono::Duration::minutes(2)
            } else {
                now
            };
            app.reminder_reply(
                tag,
                if cause == "error" {
                    Err("offline".into())
                } else {
                    Ok(v)
                },
                received,
            );
            assert!(app.daily.reminders.alerts.is_empty(), "{cause}");
            screen.worker.pending.clear();
            screen.worker.last_args = None;
            screen.frame(None, |ui, w| app.request_upcoming(ui.ctx(), w, now));
            assert!(screen.worker.last_args.is_none(), "{cause}");
        }
    }
    #[test]
    fn visible_window_reused_and_old_reply_cannot_supersede_newer_evidence() {
        let (mut app, now, v) = example();
        let mut screen = Screen::new();
        screen.frame(None, |ui, w| app.request_upcoming(ui.ctx(), w, now));
        let tag = app.daily.reminders.pending.as_ref().unwrap().tag;
        app.anchor = now.with_timezone(&app.system).date_naive();
        app.page = serde_json::from_value(v.clone()).unwrap();
        app.seed_reminders(now);
        assert_eq!(app.daily.reminders.alerts.len(), 1);
        assert!(app.daily.reminders.pending.is_none());
        app.reminder_reply(tag, Err("obsolete".into()), now);
        assert!(!app.daily.reminders.failed);
        screen.worker.pending.clear();
        screen.worker.last_args = None;
        screen.frame(None, |ui, w| app.request_upcoming(ui.ctx(), w, now));
        assert!(screen.worker.last_args.is_none());
        app.daily.offline = true;
        assert!(
            app.daily
                .visible_reminders(now.with_timezone(&app.system))
                .is_empty()
        );
        app.daily.offline = false;
        assert!(
            app.daily
                .visible_reminders((now + chrono::Duration::minutes(6)).with_timezone(&app.system))
                .is_empty()
        );
        app.page.owner_accounts = vec!["another@example.invalid".to_owned()];
        app.daily.bind(&app.page, true, &[]);
        assert!(app.daily.reminders.alerts.is_empty());
    }
    #[test]
    fn simultaneous_alerts_target_one_occurrence_without_exposing_titles_on_other_screens() {
        let (mut app, now, mut page) = example();
        let local = now.with_timezone(&app.system);
        let items = page["items"].as_array_mut().unwrap();
        items.truncate(2);
        for event in items.iter_mut() {
            event["start"] = json!("2027-03-16T04:00:00Z");
            event["video"] = json!("https://meeting.example.invalid/room");
        }
        items[1]["occurrence"] = json!("second");
        items[1]["title"] = json!("Mock planning");
        app.daily
            .reminders
            .collect(&serde_json::from_value(page).unwrap(), now);
        let mut screen = Screen::new();
        screen.events(vec![], |ctx, _| {
            view::style(ctx);
            view::contrast(ctx, true);
            ctx.set_zoom_factor(1.8);
        });
        let both = app.daily.visible_reminders(local);
        assert_eq!(both, vec![0, 1]);
        screen.frame(None, |ui, _| app.daily.alerts(ui, local, false, &both));
        assert!(screen.has("Dismiss · Upcoming event · 12:00 AM EDT · 2 of 2"));
        assert!(!screen.has("Mock") && !screen.has("Join"));
        app.mode = Mode::Agenda;
        app.actions.sample_composition();
        let draft = app.actions.composition();
        for click in [
            None,
            Some("Snooze 1 min · Mock planning · 12:00 AM EDT · 2 of 2"),
        ] {
            screen.frame(click, |ui, _| app.daily.alerts(ui, local, true, &both));
            assert!(screen.has("Join · Mock standup · 12:00 AM EDT · 1 of 2"));
            assert!(screen.has("In 5 min"));
            assert!(!screen.has("Snooze 5 min"));
        }
        let first = app.daily.visible_reminders(local);
        assert_eq!(first, vec![0]);
        for click in [None, Some("Dismiss · Mock standup · 12:00 AM EDT")] {
            screen.frame(click, |ui, _| app.daily.alerts(ui, local, true, &first));
        }
        app.mode = Mode::Day;
        assert!(
            app.daily
                .visible_reminders(local + chrono::Duration::seconds(59))
                .is_empty()
        );
        assert_eq!(
            app.daily
                .visible_reminders(local + chrono::Duration::minutes(1)),
            vec![1]
        );
        let near = local + chrono::Duration::minutes(4);
        screen.frame(None, |ui, _| app.daily.alerts(ui, near, true, &[1]));
        assert!(screen.has("In 1 min"));
        assert!(!screen.has("Snooze"));
        assert_eq!(app.actions.composition(), draft);
        assert!(screen.worker.last_args.is_none());
    }

    fn device_example() -> (Agenda, DateTime<Utc>, Value) {
        let (mut app, now, mut page) = example();
        app.paired = false;
        app.device_keys = vec!["chosen".into()];
        app.daily.bind(&app.page, false, &app.device_keys);
        page["items"].as_array_mut().unwrap().truncate(1);
        page["items"][0]["endpoint"] = json!("chosen");
        page["read_only"] = json!(true);
        page["missing_receipts"] = json!(false);
        page["coverage"] = json!([{"key":"chosen","busy":1,"covered":0,"partial":0,"missing":0}]);
        (app, now, page)
    }

    #[test]
    fn device_reminders_require_the_same_selection_in_both_read_paths() {
        for cause in [
            "different",
            "missing",
            "duplicate",
            "no-id",
            "foreign",
            "copy",
            "invitation",
            "access",
            "no-receipts-flag",
            "date",
            "valid",
        ] {
            let (mut app, now, mut page) = device_example();
            match cause {
                "different" => page["coverage"][0]["key"] = json!("other"),
                "missing" => page["coverage"] = json!([]),
                "duplicate" => page["coverage"] = json!([page["coverage"][0], page["coverage"][0]]),
                "no-id" => page["items"][0]["endpoint"] = Value::Null,
                "foreign" => page["items"][0]["endpoint"] = json!("other"),
                "copy" => page["items"][0]["copies"] = json!([{"endpoint":"other"}]),
                "invitation" => page["items"][0]["invitations"] = json!([{"endpoint":"other"}]),
                "access" => page["read_only"] = json!(false),
                "no-receipts-flag" => {
                    page.as_object_mut().unwrap().remove("missing_receipts");
                }
                _ => (),
            }
            let valid = cause == "valid";
            let mut screen = Screen::new();
            screen.frame(None, |ui, w| app.request_upcoming(ui.ctx(), w, now));
            let tag = app.daily.reminders.pending.as_ref().unwrap().tag;
            page["days"] = json!(if cause == "date" { 3 } else { 2 });
            app.reminder_reply(tag, Ok(page.clone()), now);
            assert_eq!(app.daily.reminders.failed, !valid, "{cause}");
            assert_eq!(
                app.daily.reminders.alerts.len(),
                usize::from(valid),
                "{cause}"
            );
            page["days"] = json!(app.read_range().1 + u64::from(cause == "date"));
            let key = app.requested.clone();
            app.accept(&key, Ok(page));
            assert_eq!(app.error.is_none(), valid, "{cause}");
            assert_eq!(app.page.items.len(), usize::from(valid), "{cause}");
        }
    }

    #[test]
    fn unavailable_device_receipts_pause_even_seeded_alerts_until_explicit_retry() {
        let (mut app, now, mut page) = device_example();
        app.anchor = now.with_timezone(&app.system).date_naive();
        let local = now.with_timezone(&app.system);
        app.page = serde_json::from_value(page.clone()).unwrap();
        app.seed_reminders(now);
        assert_eq!(app.daily.visible_reminders(local), vec![0]);
        app.page.missing_receipts = true;
        app.seed_reminders(now);
        assert!(app.daily.reminders.failed);
        assert!(app.daily.visible_reminders(local).is_empty());
        let mut screen = Screen::new();
        screen.frame(None, |ui, w| app.request_upcoming(ui.ctx(), w, now));
        assert!(screen.worker.last_args.is_none());
        screen.events(vec![], |ctx, w| app.reminder_bar(ctx, w, true));
        assert!(screen.has("Reminders are paused"));
        screen.activate("Retry reminders", |ctx, w| app.reminder_bar(ctx, w, true));
        screen.frame(None, |ui, w| app.request_upcoming(ui.ctx(), w, now));
        let tag = app.daily.reminders.pending.as_ref().unwrap().tag;
        page["missing_receipts"] = json!(true);
        app.reminder_reply(tag, Ok(page), now);
        assert!(app.daily.reminders.failed);
        assert!(app.daily.reminders.alerts.is_empty());
    }

    #[test]
    fn fall_back_and_different_originals_have_independent_reminders() {
        let (mut app, _, mut v) = example();
        let now: DateTime<Utc> = "2027-11-07T05:55:00Z".parse().unwrap();
        let rows = v["items"].as_array_mut().unwrap();
        rows.truncate(2);
        for row in rows.iter_mut() {
            row["start"] = json!("2027-11-07T01:05:00-05:00");
            row["end"] = json!("2027-11-07T01:35:00-05:00");
        }
        rows[1]["occurrence"] = json!("different-original");
        app.daily
            .reminders
            .collect(&serde_json::from_value(v).unwrap(), now);
        let local = now.with_timezone(&app.system);
        assert_eq!(local.hour(), 1);
        assert_eq!(app.daily.visible_reminders(local).len(), 2);
        app.daily.quiet = [0, 2];
        assert!(app.daily.visible_reminders(local).is_empty());
    }
    #[test]
    fn standalone_and_device_reads_leave_view_cursors_and_selection_untouched() {
        let (mut app, _, _) = example();
        app.paired = false;
        let (args, input) = app.agenda_query(example_date(), 2, None);
        assert_eq!(
            args,
            words(&["agenda", "--from", "2027-03-16", "--days", "2"])
        );
        assert!(input.is_none());
        app.device_keys = vec!["chosen".into()];
        let (args, input) = app.agenda_query(example_date(), 2, None);
        assert_eq!(
            args,
            words(&[
                "mac",
                "compare",
                "--include-agenda",
                "--from",
                "2027-03-16",
                "--days",
                "2",
                "--calendar",
                "chosen"
            ])
        );
        assert!(input.is_none());
    }
}
