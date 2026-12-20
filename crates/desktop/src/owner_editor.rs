//! Original event actions. No automatic write on launch, selection or refresh.
use super::*;
use crate::guest_picker;
use chrono::{NaiveDateTime, NaiveTime, TimeDelta, Utc};
use egui::{Align, Button, Layout, ScrollArea, TextEdit, vec2};
use ring::rand::{SecureRandom, SystemRandom};
use view::{INK, PINE, WASH};

#[derive(Clone, Default, Deserialize, serde::Serialize)]
#[serde(default)]
pub(super) struct Control {
    kind: String,
    reason: String,
    can_propose: bool,
    event: String,
    proof: String,
    start: String,
    end: String,
    shared: bool,
    rich: bool,
}

#[derive(Clone, PartialEq, Deserialize, serde::Serialize)]
struct Values {
    title: String,
    from: NaiveDate,
    to: NaiveDate,
    start: String,
    end: String,
    all_day: bool,
    place: String,
    notes: String,
    busy: bool,
    visibility: String,
}
fn clock(text: &str) -> Option<NaiveTime> {
    let text = text.trim().to_uppercase();
    ["%H:%M", "%I:%M %p", "%I:%M%p", "%I %p", "%I%p"]
        .iter()
        .find_map(|fmt| NaiveTime::parse_from_str(&text, fmt).ok())
}
impl Values {
    fn interval(&self) -> Option<(NaiveDateTime, NaiveDateTime)> {
        if self.all_day {
            Some((
                self.from.and_time(NaiveTime::MIN),
                self.to.succ_opt()?.and_time(NaiveTime::MIN),
            ))
        } else {
            Some((
                self.from.and_time(clock(&self.start)?),
                self.to.and_time(clock(&self.end)?),
            ))
        }
    }
    fn project(&self, from: Tz, to: Tz) -> Result<Self, &'static str> {
        let mut values = self.clone();
        if self.all_day {
            return Ok(values);
        }
        let (start, end) = self
            .interval()
            .ok_or("Enter a start and end time before switching zones.")?;
        let convert = |d| {
            let instant = zones::wall(d, from)?.with_timezone(&to);
            let local = instant.naive_local();
            zones::wall(local, to)?;
            Ok::<_, &'static str>(local)
        };
        values.set_times(convert(start)?, convert(end)?);
        Ok(values)
    }
    fn set_times(&mut self, start: NaiveDateTime, end: NaiveDateTime) {
        self.from = start.date();
        self.to = end.date();
        self.start = start.format("%H:%M").to_string();
        self.end = end.format("%H:%M").to_string();
    }
    fn changes(&self, old: Option<&Values>) -> Result<Value, &'static str> {
        let mut v = json!({});
        if self.title.trim().is_empty() {
            return Err("Enter an event title.");
        }
        if old.is_none_or(|q| q.title != self.title) {
            v["title"] = json!(self.title.trim());
        }
        if old.map_or(!self.place.is_empty(), |q| q.place != self.place) {
            v["place"] = json!(self.place);
        }
        if old.map_or(!self.notes.is_empty(), |q| q.notes != self.notes) {
            v["notes"] = json!(self.notes);
        }
        if old.is_none_or(|q| q.busy != self.busy) {
            v["busy"] = json!(self.busy);
        }
        if old.is_none_or(|q| q.visibility != self.visibility) {
            v["visibility"] = json!(self.visibility);
        }
        let (start, end) = self.interval().ok_or("Use a time like 9:30 AM or 14:30.")?;
        if old.is_none_or(|q| q.interval() != Some((start, end)) || q.all_day != self.all_day) {
            if start >= end {
                return Err("The end must be after the start.");
            }
            v["when"] = json!({"start":start.format("%Y-%m-%d %H:%M").to_string(),
                "end":end.format("%Y-%m-%d %H:%M").to_string(),"day":self.all_day});
        }
        if v == json!({}) {
            return Err("No changes yet.");
        }
        Ok(v)
    }
}

#[derive(Clone, Deserialize, serde::Serialize)]
struct Draft {
    #[serde(default)]
    selection: Option<String>,
    cancel: bool,
    confirm: bool,
    reminder: Option<i32>,
    #[serde(alias = "weekly")]
    occurrences: u8,
    #[serde(default)]
    daily: bool,
    #[serde(default)]
    conference: bool,
    #[serde(default)]
    existing_call: bool,
    #[serde(default)]
    event_zone: bool,
    #[serde(default)]
    proposing: bool,
    old_guests: String,
    organizer: String,
    account: String,
    zone: String,
    display: Tz,
    zone_query: String,
    #[serde(skip)]
    zone_warning: Option<&'static str>,
    control: Option<Control>,
    nonce: String,
    guests: String,
    #[serde(default)]
    guest_input: String,
    initial: Option<Values>,
    values: Values,
    response: Option<String>,
    repeating: bool,
    focus: bool,
    month: [Option<NaiveDate>; 2],
}
impl Draft {
    fn new(
        account: String,
        zone: String,
        day: NaiveDate,
        display: Tz,
        at: Option<DateTime<Tz>>,
    ) -> Option<Self> {
        zone.parse::<Tz>().ok()?;
        let now = Utc::now().with_timezone(&display);
        let start = if let Some(t) = at {
            t.with_timezone(&display).naive_local()
        } else if day == now.date_naive() {
            let minutes = ((now.hour() * 60 + now.minute()) / 15 + 1) * 15;
            day.and_time(NaiveTime::MIN) + TimeDelta::minutes(i64::from(minutes))
        } else {
            day.and_hms_opt(9, 0, 0)?
        };
        let end = start + TimeDelta::minutes(30);
        let mut nonce = [0u8; 16];
        SystemRandom::new().fill(&mut nonce).ok()?;
        let values = Values {
            title: String::new(),
            from: start.date(),
            to: end.date(),
            start: start.format("%H:%M").to_string(),
            end: end.format("%H:%M").to_string(),
            all_day: false,
            place: String::new(),
            notes: String::new(),
            busy: true,
            visibility: "default".into(),
        };
        Some(Self {
            selection: None,
            cancel: false,
            confirm: false,
            reminder: None,
            occurrences: 1,
            daily: false,
            conference: false,
            existing_call: false,
            event_zone: false,
            proposing: false,
            old_guests: String::new(),
            organizer: String::new(),
            account,
            zone,
            display,
            zone_query: String::new(),
            zone_warning: None,
            control: None,
            nonce: nonce.iter().map(|n| format!("{n:02x}")).collect(),
            guests: String::new(),
            guest_input: String::new(),
            initial: None,
            values,
            response: None,
            repeating: false,
            focus: true,
            month: [None, None],
        })
    }
    fn existing(e: &Event, zone: &str, response: Option<&'static str>) -> Option<Self> {
        let d = e.details.as_ref()?;
        let c = d.control.as_ref()?;
        let from = NaiveDateTime::parse_from_str(&c.start, "%Y-%m-%d %H:%M").ok()?;
        let to = NaiveDateTime::parse_from_str(&c.end, "%Y-%m-%d %H:%M").ok()?;
        let values = Values {
            title: e.title.clone(),
            from: from.date(),
            to: if e.all_day {
                to.date().pred_opt()?
            } else {
                to.date()
            },
            start: if e.all_day {
                "09:00".into()
            } else {
                from.format("%H:%M").to_string()
            },
            end: if e.all_day {
                "09:30".into()
            } else {
                to.format("%H:%M").to_string()
            },
            all_day: e.all_day,
            place: e.location.clone().unwrap_or_default(),
            notes: d.notes.clone(),
            busy: e.busy.unwrap_or(true),
            visibility: e.privacy.clone().unwrap_or_else(|| "default".into()),
        };
        let guests = d
            .guests
            .iter()
            .filter(|g| !g.owner)
            .map(|g| g.email.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        Some(Self {
            selection: None,
            old_guests: guests.clone(),
            guests,
            guest_input: String::new(),
            organizer: e.organizer.clone().unwrap_or_default(),
            cancel: false,
            confirm: false,
            reminder: None,
            occurrences: 1,
            daily: false,
            conference: false,
            existing_call: e.video.is_some(),
            event_zone: false,
            proposing: false,
            account: e.endpoint.clone()?,
            zone: zone.into(),
            display: zone.parse().ok()?,
            zone_query: String::new(),
            zone_warning: None,
            control: Some(c.clone()),
            nonce: String::new(),
            initial: Some(values.clone()),
            values,
            response: response.map(str::to_owned),
            repeating: d.repeating,
            focus: false,
            month: [None, None],
        })
    }
    fn switch_zone(&mut self, z: Tz) -> Result<(), &'static str> {
        let next = self.values.project(self.display, z)?;
        let old = self
            .initial
            .as_ref()
            .map(|v| v.project(self.display, z))
            .transpose()?;
        self.values = next;
        self.initial = old;
        self.display = z;
        self.month = [None, None];
        Ok(())
    }
    fn invitees(&self) -> Vec<&str> {
        guest_picker::addresses(&self.guests)
            .chain(guest_picker::addresses(&self.guest_input))
            .collect()
    }
    fn request(&self) -> Result<Value, &'static str> {
        if !self.cancel
            && self.response.is_none()
            && (!guest_picker::valid_list(&self.invitees(), &self.account)
                || (!self.guest_input.trim().is_empty()
                    && guest_picker::addresses(&self.guest_input).next().is_none()))
        {
            return Err(
                "Select a name or enter a full email. Exclude yourself and repeated guests.",
            );
        }
        let mut value = json!({"account":self.account,"zone":self.zone});
        if let Some(c) = &self.control {
            value["event"] = json!(c.event);
            value["proof"] = json!(c.proof);
            if let Some(r) = &self.response {
                if c.kind != "respond" {
                    return Err("This invitation cannot be answered.");
                }
                if self.proposing {
                    if !c.can_propose
                        || self.selection.is_none()
                        || self.values.all_day
                        || r != "tentative"
                    {
                        return Err("This invitation does not allow time proposals.");
                    }
                    let z = self
                        .zone
                        .parse()
                        .map_err(|_| "Refresh to check the calendar time zone.")?;
                    let proposed = self.values.project(self.display, z)?;
                    let old = self
                        .initial
                        .as_ref()
                        .ok_or("Refresh the original invitation.")?
                        .project(self.display, z)?;
                    let changes = proposed.changes(Some(&old))?;
                    if !changes["when"].is_object()
                        || changes.as_object().is_none_or(|o| o.len() != 1)
                    {
                        return Err("Choose a different start or end time.");
                    }
                    value["mode"] = json!("propose");
                    value["changes"] = changes;
                } else {
                    value["mode"] = json!("respond");
                }
                value["response"] = json!(r);
                value["notify"] = json!(true);
                return Ok(value);
            }
            if c.kind != "edit" {
                return Err("Only the organizer can edit this event.");
            }
            if self.cancel {
                if !self.confirm {
                    return Err("Confirm removal before submitting.");
                }
                value["mode"] = json!("cancel");
                value["notify"] = json!(c.shared);
                value["changes"] = json!({"confirm":true});
                return Ok(value);
            }
            value["mode"] = json!("edit");
            value["notify"] = json!(c.shared || !self.invitees().is_empty());
        } else {
            let guests = self.invitees();
            value["mode"] = json!("create");
            value["notify"] = json!(!guests.is_empty());
            value["nonce"] = json!(self.nonce);
            value["guests"] = json!(guests);
        }
        let guests_changed = self.control.is_some()
            && (!self.guest_input.trim().is_empty() || self.guests != self.old_guests);
        let set_zone = self.event_zone && !self.values.all_day;
        let repeats = self.occurrences > 1;
        if repeats && self.repeating {
            return Err("Open the original to change an existing series.");
        }
        let mut changes = match self.values.changes(self.initial.as_ref()) {
            Err("No changes yet.")
                if guests_changed
                    || self.reminder.is_some()
                    || repeats
                    || set_zone
                    || self.conference =>
            {
                json!({})
            }
            other => other?,
        };
        if guests_changed {
            changes["guests"] = json!(self.invitees());
        }
        if let Some(minutes) = self.reminder {
            changes["reminder"] = json!(minutes);
        }
        if self.conference {
            if self.existing_call {
                return Err("Manage the existing conference in the original calendar.");
            }
            changes["conference"] = json!(true);
        }
        if repeats {
            changes["repeat"] =
                json!({"frequency":if self.daily{"daily"}else{"weekly"},"count":self.occurrences});
        }
        if repeats || set_zone {
            changes["when"] = self.values.changes(None)?["when"].clone();
            if !self.values.all_day {
                self.values.project(self.display, self.display)?;
                changes["event_zone"] = json!(self.display.name());
            }
        }
        if changes.get("when").is_some()
            && !self.values.all_day
            && changes.get("event_zone").is_none()
        {
            let source = self
                .zone
                .parse()
                .map_err(|_| "Refresh the calendar to check its time zone.")?;
            let v = self.values.project(self.display, source)?;
            let (a, b) = v.interval().ok_or("Check the selected time.")?;
            if a >= b {
                return Err("Choose a time outside the repeated hour.");
            }
            changes["when"]["start"] = json!(a.format("%Y-%m-%d %H:%M").to_string());
            changes["when"]["end"] = json!(b.format("%Y-%m-%d %H:%M").to_string());
        }
        value["changes"] = changes;
        Ok(value)
    }

    fn submit_label(&self) -> &'static str {
        if self.proposing {
            return "Send proposal and Maybe";
        }
        if let Some(response) = self.response.as_deref() {
            match response {
                "accepted" => "Send Yes",
                "tentative" => "Send Maybe",
                _ => "Send No",
            }
        } else if let Some(c) = &self.control {
            if self.cancel {
                if c.shared {
                    "Cancel and notify everyone"
                } else {
                    "Delete personal event"
                }
            } else if c.shared || !self.invitees().is_empty() {
                "Save and notify guests"
            } else {
                "Save changes"
            }
        } else if self.invitees().is_empty() {
            "Create event"
        } else {
            "Create and send invitations"
        }
    }
    fn form(
        &mut self,
        ui: &mut Ui,
        accounts: &[String],
        providers: &BTreeMap<String, Value>,
        picker: &mut guest_picker::Picker,
        online: bool,
    ) {
        let standalone = self.selection.is_some();
        let account = providers.get(&self.account);
        let outlook = account.is_some_and(|p| p["kind"] == "outlook");
        let device = account.is_some_and(|p| p["kind"] == "device");
        let service = if outlook { "Outlook" } else { "Google" };
        let identity = account
            .and_then(|p| p["identity"].as_str())
            .unwrap_or(&self.account)
            .to_string();
        let v = &mut self.values;
        if self.response.is_some() {
            ui.label(
                RichText::new(&v.title)
                    .size(21.)
                    .family(view::semibold())
                    .color(INK),
            );
            let at = if v.all_day {
                "All day".into()
            } else {
                v.start.clone()
            };
            ui.label(format!(
                "{}   ·   {}   ·   {}",
                v.from.format("%a, %b %-d"),
                at,
                self.display
            ));
            ui.add_space(6.);
            ui.strong(&identity);
            if self.proposing {
                ui.label(format!("{service} will send a tentative reply and your proposed time to {}. Only the organizer can change the meeting.", self.organizer));
                let today = Utc::now().with_timezone(&self.display).date_naive();
                date_line(
                    ui,
                    "Propose",
                    &mut v.from,
                    &mut self.month[0],
                    &mut v.start,
                    false,
                    today,
                );
                date_line(
                    ui,
                    "Until",
                    &mut v.to,
                    &mut self.month[1],
                    &mut v.end,
                    false,
                    today,
                );
            } else {
                ui.label(format!(
                    "{service} will share your reply with the organizer {}.",
                    self.organizer
                ));
                if self.response.as_deref() == Some("declined") {
                    muted(
                        ui,
                        "Declining can remove this invitation from your calendar. Other people keep the meeting.",
                    );
                }
            }
            return;
        }
        if let Some(control) = &self.control
            && !device
        {
            ui.checkbox(
                &mut self.cancel,
                if control.shared {
                    "Cancel this meeting for everyone"
                } else {
                    "Delete this personal event"
                },
            );
            if self.cancel {
                let original = self.initial.as_ref().unwrap_or(v);
                ui.strong(&original.title);
                ui.label(format!(
                    "{} · {} · {} {}",
                    self.account,
                    original.from,
                    if original.all_day {
                        "All day"
                    } else {
                        &original.start
                    },
                    self.display
                ));
                if !self.old_guests.is_empty() {
                    ui.label(format!("{service} will notify {}", self.old_guests));
                }
                ui.checkbox(
                    &mut self.confirm,
                    if self.repeating {
                        "Remove only this occurrence."
                    } else {
                        "I understand this removes the original event."
                    },
                );
                return;
            }
            self.confirm = false;
        }
        let title = ui.add(
            TextEdit::singleline(&mut v.title)
                .hint_text("Event title")
                .font(egui::FontId::proportional(22.))
                .desired_width(f32::INFINITY)
                .margin(vec2(10., 8.)),
        );
        if self.focus {
            title.request_focus();
            self.focus = false;
        }
        ui.horizontal_wrapped(|ui| {
            muted(ui, "Calendar");
            if self.control.is_none() {
                egui::ComboBox::from_id_salt("owner-calendar")
                    .width(285.)
                    .selected_text(source_name(&self.account, providers))
                    .show_ui(ui, |ui| {
                        for account in accounts {
                            if ui
                                .selectable_value(
                                    &mut self.account,
                                    account.clone(),
                                    source_name(account, providers),
                                )
                                .changed()
                                && standalone
                            {
                                self.selection = providers
                                    .get(account)
                                    .and_then(|p| p["selection"].as_str())
                                    .map(str::to_owned);
                            }
                        }
                    });
            } else {
                ui.strong(source_name(&self.account, providers));
            }
        });
        if standalone {
            if let Some(address) = providers
                .get(&self.account)
                .and_then(|p| p["identity"].as_str())
            {
                muted(ui, format!("Acting as {address}"));
            }
            if self.control.is_none() {
                if !providers
                    .get(&self.account)
                    .is_some_and(|p| p["conference"] == true)
                {
                    self.conference = false;
                }
                if providers
                    .get(&self.account)
                    .is_some_and(|p| p["kind"] == "outlook")
                    && self.reminder == Some(-1)
                {
                    self.reminder = None;
                }
            }
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(!self.repeating, |ui| {
                ui.checkbox(&mut v.all_day, "All day");
            });
        });
        if !self.values.all_day {
            let mut selected = None;
            ui.menu_button(
                format!("Time zone   ·   {}", self.display.name().replace('_', " ")),
                |ui| {
                    selected =
                        zones::picker(ui, &mut self.zone_query, Some(self.display), "", Utc::now())
                            .flatten();
                },
            );
            if let Some(z) = selected {
                self.zone_warning = self.switch_zone(z).err();
                if self.zone_warning.is_none() {
                    self.event_zone = true;
                }
            }
            if self.event_zone {
                muted(
                    ui,
                    format!(
                        "Save in {}. Switching time zones keeps the same instant.",
                        self.display
                    ),
                );
            }
            if let Some(reason) = self.zone_warning {
                ui.colored_label(Color32::DARK_RED, reason);
            }
        }
        let v = &mut self.values;
        let today = Utc::now().with_timezone(&self.display).date_naive();
        let before = v.interval();
        let old_day = v.from;
        date_line(
            ui,
            "Starts",
            &mut v.from,
            &mut self.month[0],
            &mut v.start,
            v.all_day,
            today,
        );
        if let Some((a, b)) = before
            && let Some((s, _)) = v.interval()
            && (s != a || old_day != v.from)
        {
            let end = s + (b - a);
            v.to = if v.all_day {
                end.date() - Days::new(1)
            } else {
                end.date()
            };
            if !v.all_day {
                v.end = end.format("%H:%M").to_string();
            }
            self.month[1] = None;
        }
        date_line(
            ui,
            if v.all_day { "Through" } else { "Ends" },
            &mut v.to,
            &mut self.month[1],
            &mut v.end,
            v.all_day,
            today,
        );
        if !v.all_day {
            ui.horizontal_wrapped(|ui| {
                muted(ui, "Duration");
                for (n, label) in [
                    (15, "15 min"),
                    (30, "30 min"),
                    (45, "45 min"),
                    (60, "1 hour"),
                    (90, "90 min"),
                ] {
                    if ui.small_button(label).clicked()
                        && let Some(t) = clock(&v.start)
                    {
                        let end = v.from.and_time(t) + TimeDelta::minutes(n);
                        v.to = end.date();
                        v.end = end.format("%H:%M").to_string();
                    }
                }
            });
        }
        ui.separator();
        if !v.all_day
            && let Ok(owner) = self.zone.parse::<Tz>()
            && self.display != owner
            && let Ok(local) = v.project(self.display, owner)
            && let Some((a, b)) = local.interval()
        {
            muted(
                ui,
                format!(
                    "{}  ·  {} – {}",
                    zones::title(owner),
                    a.format("%a %-I:%M %p"),
                    b.format("%a %-I:%M %p")
                ),
            );
        }
        entry(
            ui,
            "Location or meeting link",
            &mut v.place,
            "Room, address or https:// meeting link",
        );
        if !device {
            let can_add = !standalone
                || providers
                    .get(&self.account)
                    .is_some_and(|p| p["conference"] == true);
            if self.existing_call {
                muted(
                    ui,
                    "Existing call details stay attached. Use the original calendar to replace the call.",
                );
            } else if can_add {
                ui.checkbox(
                    &mut self.conference,
                    if providers
                        .get(&self.account)
                        .is_some_and(|p| p["kind"] == "outlook")
                    {
                        "Add a Teams meeting"
                    } else {
                        "Add a Google Meet call"
                    },
                );
                if self.conference {
                    muted(
                        ui,
                        "Everyone invited to this event can see the new call link.",
                    );
                }
            } else {
                muted(
                    ui,
                    "This calendar did not confirm permission to create an online meeting. Paste an existing link above.",
                );
            }
            picker.show(
                ui,
                &self.account,
                providers.get(&self.account),
                &mut self.guests,
                &mut self.guest_input,
                online,
            );
            if self.control.as_ref().is_some_and(|c| c.shared) {
                muted(
                    ui,
                    format!(
                        "{service} may notify all guests, including people removed from the meeting. Current guests · {}",
                        self.old_guests
                    ),
                );
            }
            if !self.repeating {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Repeat");
                    if ui.selectable_label(self.occurrences == 1, "Once").clicked() {
                        self.occurrences = 1;
                    }
                    for (daily, label) in [(true, "Daily"), (false, "Weekly")] {
                        if ui
                            .selectable_label(self.occurrences > 1 && self.daily == daily, label)
                            .clicked()
                        {
                            self.daily = daily;
                            self.occurrences = self.occurrences.max(2);
                        }
                    }
                    if self.occurrences > 1 {
                        let maximum = if standalone {
                            99
                        } else if self.daily {
                            30
                        } else {
                            5
                        };
                        self.occurrences = self.occurrences.min(maximum);
                        ui.add(egui::DragValue::new(&mut self.occurrences).range(2..=maximum));
                        ui.label("occurrences");
                    }
                });
                if self.occurrences > 1 {
                    muted(
                        ui,
                        format!(
                            "Includes the first occurrence. The whole series uses {}.",
                            self.display
                        ),
                    );
                    if !standalone {
                        muted(ui, "Every occurrence must fit within the next 30 days.");
                    }
                }
            } else {
                muted(
                    ui,
                    "This change applies to one occurrence. Open the original calendar to change the series.",
                );
            }
            ui.menu_button(
                match self.reminder {
                    None => "Keep provider reminders".to_string(),
                    Some(-1) => "Use provider defaults".into(),
                    Some(0) => "Turn off provider reminders".into(),
                    Some(m) => format!("Provider alert · {m} min before"),
                },
                |ui| {
                    ui.selectable_value(&mut self.reminder, None, "Keep provider reminders");
                    if providers
                        .get(&self.account)
                        .is_none_or(|p| p["kind"] != "outlook")
                    {
                        ui.selectable_value(&mut self.reminder, Some(-1), "Use provider defaults");
                    }
                    ui.selectable_value(&mut self.reminder, Some(0), "No provider alerts");
                    for m in [5, 10, 15, 30, 60] {
                        ui.selectable_value(
                            &mut self.reminder,
                            Some(m),
                            format!("{m} minutes before"),
                        );
                    }
                },
            );
            if self.reminder.is_some() {
                muted(ui, "This replaces your provider alerts for this event.");
            }
        } else {
            muted(
                ui,
                "Personal appointment on this Mac. The calendar’s sharing settings apply. Use the original calendar to invite guests or set alerts.",
            );
        }
        let rich = self.control.as_ref().is_some_and(|c| c.rich);
        let id = ui.label("Notes").id;
        ui.add_enabled(
            !rich,
            TextEdit::multiline(&mut v.notes)
                .desired_rows(3)
                .desired_width(f32::INFINITY)
                .hint_text("Agenda or meeting notes"),
        )
        .labelled_by(id);
        if rich {
            muted(
                ui,
                "Open the original to edit formatted notes. Other edits preserve the formatting.",
            );
        }
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut v.busy, "Show as busy");
            if device {
                return;
            }
            ui.separator();
            egui::ComboBox::from_id_salt("owner-privacy")
                .selected_text(if v.visibility == "default" {
                    "Calendar default"
                } else {
                    &v.visibility
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        &mut v.visibility,
                        "default".to_string(),
                        "Calendar default",
                    );
                    ui.selectable_value(&mut v.visibility, "private".to_string(), "Private");
                });
        });
    }
}
fn source_name<'a>(id: &'a str, providers: &'a BTreeMap<String, Value>) -> &'a str {
    providers
        .get(id)
        .and_then(|p| p["label"].as_str())
        .unwrap_or(id)
}
fn entry(ui: &mut Ui, label: &str, value: &mut String, hint: &str) {
    let id = ui.label(label).id;
    ui.add(
        TextEdit::singleline(value)
            .hint_text(hint)
            .desired_width(f32::INFINITY)
            .margin(vec2(9., 6.)),
    )
    .labelled_by(id);
}
fn date_line(
    ui: &mut Ui,
    label: &str,
    date: &mut NaiveDate,
    month: &mut Option<NaiveDate>,
    time: &mut String,
    day: bool,
    today: NaiveDate,
) {
    ui.push_id(label, |ui| {
        ui.horizontal_wrapped(|ui| {
            let id = ui.add_sized([62., 26.], egui::Label::new(label)).id;
            ui.menu_button(date.format("%a, %b %-d, %Y  ▾").to_string(), |ui| {
                ui.set_width(216.);
                if let Some(d) = calendar_ui::mini_month(ui, *date, month, true, today) {
                    *date = d;
                    ui.close();
                }
            });
            if !day {
                ui.add(
                    TextEdit::singleline(time)
                        .desired_width(85.)
                        .hint_text("09:30"),
                )
                .labelled_by(id);
                ui.menu_button("Time ▾", |ui| {
                    ScrollArea::vertical().max_height(205.).show(ui, |ui| {
                        for minutes in (0..1440).step_by(15) {
                            let s = format!("{:02}:{:02}", minutes / 60, minutes % 60);
                            let row = ui.selectable_label(*time == s, &s);
                            if *time == s && ui.is_sizing_pass() {
                                row.scroll_to_me(Some(Align::Center))
                            }
                            if row.clicked() {
                                *time = s;
                                ui.close();
                            }
                        }
                    });
                });
            }
        });
    });
}

#[derive(Default)]
pub(super) struct Actions {
    draft: Option<Draft>,
    picker: guest_picker::Picker,
    running: bool,
    uncertain: bool,
    error: Option<String>,
    notice: Option<String>,
    latest: Option<Draft>,
    conflict: bool,
    preparing: Option<Value>,
    preview: Option<(Value, Value)>,
}
impl Actions {
    #[cfg(test)]
    pub(super) fn sample_composition(&mut self) {
        let mut draft = Draft::new(
            "host@example.invalid".into(),
            "UTC".into(),
            chrono::NaiveDate::from_ymd_opt(2027, 3, 16).unwrap(),
            chrono_tz::UTC,
            None,
        )
        .unwrap();
        draft.guest_input = "Ave".into();
        draft.guests = "invited@example.invalid".into();
        draft.values.title = "Quartet rehearsal".into();
        self.draft = Some(draft);
    }
    #[cfg(test)]
    pub(super) fn composition(&self) -> Value {
        json!(self.draft)
    }
    pub(super) fn active(&self) -> bool {
        self.draft.is_some()
    }
}
impl Agenda {
    pub(super) fn can_create(&self) -> bool {
        (self.paired
            || (!self.page.owner_providers.is_empty()
                && (self.device_keys.is_empty()
                    || (calendar_sync_providers::STORE_EDITION
                        && self.page.owner_accounts.iter().all(|key| {
                            self.device_keys.contains(key)
                                && self
                                    .page
                                    .owner_providers
                                    .get(key)
                                    .is_some_and(|p| p["kind"] == "device")
                        })))))
            && !self.sample
            && self.loaded
            && !self.daily.offline
            && self.error.is_none()
            && self.page.errors.is_empty()
            && self
                .last_read
                .is_some_and(|r| r.elapsed() < Duration::from_secs(300))
            && !self.page.owner_accounts.is_empty()
            && !self.page.owner_zone.is_empty()
    }
    pub(super) fn begin_span(&mut self, at: DateTime<Tz>, end: DateTime<Tz>) {
        if self.actions.active() {
            return;
        }
        self.begin_at(Some(at));
        if let Some(d) = self.actions.draft.as_mut() {
            d.values.set_times(at.naive_local(), end.naive_local());
        }
    }
    pub(super) fn editable_date(&self) -> bool {
        let today = self.source_today();
        !self.paired || (today..today + Days::new(30)).contains(&self.anchor)
    }
    pub(super) fn begin_event(&mut self) {
        self.begin_at(None);
    }
    pub(super) fn begin_at(&mut self, at: Option<DateTime<Tz>>) {
        if !self.can_create() || self.actions.active() || (at.is_none() && !self.editable_date()) {
            return;
        }
        if self.daily.pending.is_some() {
            self.actions.notice =
                Some("Resume or discard the saved draft before creating another event.".into());
            return;
        }
        if !self.paired
            && self
                .filter
                .as_ref()
                .is_some_and(|k| !self.page.owner_accounts.contains(k))
        {
            self.actions.notice =
                Some("Choose your own writable calendar before creating an event.".into());
            return;
        }
        let address = self
            .filter
            .as_ref()
            .filter(|s| self.page.owner_accounts.contains(s))
            .unwrap_or(&self.page.owner_accounts[0]);
        let draft = Draft::new(
            address.clone(),
            self.page.owner_zone.clone(),
            self.anchor,
            self.display_zone(),
            at,
        )
        .map(|mut d| {
            d.selection = self
                .page
                .owner_providers
                .get(address)
                .and_then(|p| p["selection"].as_str())
                .map(str::to_owned);
            d
        });
        self.actions = Actions {
            draft,
            ..Default::default()
        };
        if !self.actions.active() {
            self.actions.notice =
                Some("Cannot verify the calendar time zone. Refresh your calendar.".into());
        }
    }
    pub(super) fn owner_buttons(&mut self, ui: &mut Ui, e: &Event) {
        if self.sample {
            return;
        }
        let account = e
            .endpoint
            .as_ref()
            .and_then(|ep| self.page.owner_providers.get(ep));
        if !self.can_create()
            || e.standalone_copy
            || e.evidence.as_deref() != Some("original")
            || !e
                .endpoint
                .as_ref()
                .is_some_and(|ep| self.page.owner_accounts.contains(ep))
        {
            muted(
                ui,
                if e.standalone_copy {
                    "Availability copy · edit its verified original."
                } else if self.daily.offline || self.error.is_some() {
                    "Read only · refresh before editing."
                } else if let Some(reason) = account.and_then(|p| p["reason"].as_str()) {
                    reason
                } else if e.editable {
                    "Only title changes are available here."
                } else {
                    "Read only · no current owner authorization for this entry."
                },
            );
            return;
        }
        let Some(c) = e.details.as_ref().and_then(|d| d.control.as_ref()) else {
            muted(
                ui,
                if self.paired {
                    "Read only · paired actions require a confirmed upcoming original within 30 days and a supported organizer or guest role. Open the original for other actions."
                } else {
                    "Read only · this calendar did not verify permission for this occurrence. Open the original for provider actions."
                },
            );
            return;
        };
        if self.daily.pending.is_some() && !self.actions.active() {
            muted(
                ui,
                "Resume or discard your saved draft before editing another event.",
            );
            return;
        }
        if c.kind == "readonly" {
            muted(ui, format!("Read only · {}", c.reason));
            return;
        }
        if c.kind == "respond" {
            if c.can_propose {
                muted(
                    ui,
                    "You can reply or send a time proposal with a tentative reply.",
                );
            } else if account.is_some_and(|p| p["kind"] == "outlook") {
                muted(
                    ui,
                    "Time proposals require a single timed invitation with organizer permission.",
                );
            } else {
                muted(
                    ui,
                    "Reply here. Use the original invitation to propose another time if the organizer permits it.",
                );
                if let Some(url) = &e.open_url {
                    calendar_ui::open(ui, "Propose in Google Calendar ↗", url, false);
                }
            }
        } else if account.is_some_and(|p| p["kind"] == "device") {
            muted(
                ui,
                "Edit this personal appointment on its original Mac calendar.",
            );
        } else if e.details.as_ref().is_some_and(|d| d.repeating) {
            muted(
                ui,
                "Edit or cancel this occurrence. Open the original to change the whole series.",
            );
        } else {
            muted(
                ui,
                "Edit the original, invite guests or remove the event. Hiding it in this view is a separate choice.",
            );
        }
        let mut proposing = false;
        let mut start = None;
        ui.push_id(("owner", &e.id), |ui| {
            if c.kind == "edit" {
                if ui
                    .add(
                        Button::new(
                            RichText::new("Edit event")
                                .color(PINE)
                                .family(view::semibold()),
                        )
                        .fill(WASH)
                        .min_size(vec2(96., 32.)),
                    )
                    .clicked()
                {
                    start = Some(None);
                }
            } else if c.kind == "respond" {
                ui.horizontal_wrapped(|ui| {
                    ui.strong("RSVP");
                    for (value, label) in [
                        ("accepted", "Yes"),
                        ("tentative", "Maybe"),
                        ("declined", "No"),
                    ] {
                        let selected = e.response.as_deref() == Some(value);
                        if ui
                            .add_enabled(
                                !selected,
                                Button::new(label)
                                    .selected(selected)
                                    .min_size(vec2(50., 30.)),
                            )
                            .clicked()
                        {
                            start = Some(Some(value));
                        }
                    }
                    if c.can_propose && ui.button("Propose time").clicked() {
                        start = Some(Some("tentative"));
                        proposing = true;
                    }
                });
            }
        });
        if let Some(answer) = start
            && !self.actions.active()
        {
            self.actions = Actions {
                draft: Draft::existing(e, &self.page.owner_zone, answer).map(|mut d| {
                    d.proposing = proposing;
                    d.selection = self
                        .page
                        .owner_providers
                        .get(&d.account)
                        .and_then(|p| p["selection"].as_str())
                        .map(str::to_owned);
                    if self.display_zone() != d.display {
                        d.zone_warning = d.switch_zone(self.display_zone()).err();
                    }
                    d
                }),
                ..Default::default()
            };
            ui.ctx().request_repaint();
        }
    }
    pub(super) fn action_notice(&mut self, ui: &mut Ui) {
        if let Some(msg) = self.actions.notice.clone() {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(PINE, msg);
                if ui.small_button("Dismiss").clicked() {
                    self.actions.notice = None;
                }
            });
        }
    }
    pub(super) fn owner_sheet(&mut self, ctx: &egui::Context, worker: &mut Worker) {
        let fresh = self.can_create()
            && !worker
                .pending
                .contains_key(&Job::Agenda(self.requested.clone()));
        let a = &mut self.actions;
        let Some(draft) = a.draft.as_mut() else {
            return;
        };
        let running = a.running || worker.pending.contains_key(&Job::OwnerEvent);
        let mut close = false;
        let mut submit = None;
        let mut keep = false;
        egui::Modal::new(egui::Id::new("edit-owner-event")).show(ctx, |ui| {
            let bounds = ctx.content_rect().size();
            ui.set_width((bounds.x - 68.).clamp(260., 485.));
            ui.spacing_mut().item_spacing = vec2(8., 8.);
            let reply = draft.response.is_some();
            ui.label(
                RichText::new(if draft.proposing {
                    "Propose a new time"
                } else if reply {
                    "Reply to invitation"
                } else if draft.control.is_some() {
                    "Edit event"
                } else {
                    "New event"
                })
                .size(19.)
                .family(view::semibold())
                .color(INK),
            );
            if draft.repeating {
                ui.colored_label(PINE, "This occurrence only");
            }
            ScrollArea::vertical()
                .auto_shrink([false, true])
                .max_height((bounds.y - 245.).max(135.))
                .show(ui, |ui| {
                    if let Some(latest) = &a.latest {
                        if draft.compare(ui, latest) {
                            a.latest = None;
                            a.error = None;
                        }
                    } else {
                        ui.add_enabled_ui(!running && !a.uncertain && !a.conflict, |ui| {
                            draft.form(ui, &self.page.owner_accounts,&self.page.owner_providers, &mut a.picker,fresh)
                        });
                    }
                });
            let request = draft.request().and_then(|mut action|{
                if draft.response.is_none() && !draft.cancel
                    && let Some(identity)=self.page.owner_providers.get(&draft.account).and_then(|p|p["identity"].as_str())
                    && !guest_picker::valid_list(&draft.invitees(),identity){
                    return Err("Remove your own address and repeated guests.");
                }
                if self.paired{
                    if draft.selection.is_some(){return Err("Reopen the connected calendar to verify this draft.");}
                }else{
                    let selection=draft.selection.as_deref().ok_or("No verified owner account.")?;
                    if !self.page.owner_providers.get(&draft.account).is_some_and(|p|p["selection"]==selection){
                        return Err("The selected account changed. Refresh the calendar.");
                    }
                    action["selection"]=json!(selection);
                }
                Ok(action)
            });
            if a.preview.as_ref().is_some_and(|(sent,_)|request.as_ref().ok()!=Some(sent)){a.preview=None;}
            if let Some((_,preview))=&a.preview{
                ui.strong(format!("Verified · {} · {}",preview["provider"].as_str().unwrap_or_default(),source_name(&draft.account,&self.page.owner_providers)));
                let people:Vec<_>=preview["notify"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                if people.is_empty(){muted(ui,"No guest notifications.");}
                else{ScrollArea::vertical().id_salt("notify").max_height(66.).show(ui,|ui|{ui.label(format!("May notify · {}",people.join(", ")));});}
            }
            if !self.daily.unlocked() && !running && !a.uncertain && !a.conflict {
                if ui.button("Protect draft on this device").on_hover_text("Use encrypted storage so this draft survives quitting the app. Nothing will be sent.").clicked(){
                    self.daily.problem=self.daily.draft(Some(json!(draft)),false).and_then(|()| self.daily.unlock()).err();
                }
                if let Some(issue)=self.daily.problem {ui.colored_label(Color32::DARK_RED,issue);}
            }
            let persist = self.daily.unlocked();
            if persist && !running && !a.uncertain && !a.conflict {
                let value = json!(draft);
                if self.daily.pending.as_ref() != Some(&value)
                    && let Err(e) = self.daily.draft(Some(value), false)
                {
                    ui.colored_label(Color32::DARK_RED, e);
                }
            }
            if !fresh {
                muted(ui, "Refresh and compare this draft before sending.");
            }
            if !persist {
                muted(ui,if reply {"You can send this reply without storage. An unsent choice stays in memory until you quit."}
                    else {"You can save the event without storage. Turn on encrypted storage to keep drafts after quitting."});
            }
            if self.paired && !reply && !draft.cancel && request.is_ok() && !draft.invitees().is_empty(){
                ScrollArea::vertical().id_salt("paired-notify").max_height(60.).show(ui,|ui|{
                    ui.label(format!("Guests to notify · {}",draft.invitees().join(", ")));
                });
            }
            if let Some(error) = &a.error {
                ui.colored_label(Color32::DARK_RED, error);
            } else if let Err(reason) = &request {
                muted(ui, *reason);
            } else if draft.proposing {
                muted(ui,"The original meeting time stays unchanged until the organizer agrees.");
            } else if reply {
                muted(ui, "Only your response will change.");
            } else if draft.control.is_none() && !draft.invitees().is_empty() {
                muted(ui, format!("Guests to notify · {}", draft.invitees().len()));
            } else {
                muted(ui, format!("Saving to {}", source_name(&draft.account,&self.page.owner_providers)));
            }
            ui.separator();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if running {
                    ui.spinner();
                    ui.label(if self.paired{"Waiting for Google…"}else{"Checking the original calendar…"});
                } else if a.uncertain {
                    close = view::primary(ui, "Close and refresh", true);
                } else {
                    if view::primary(
                        ui,
                        if !self.paired && a.preview.is_none(){"Review change"}else{draft.submit_label()},
                        request.is_ok() && fresh && a.latest.is_none() && !a.conflict,
                    ) {
                        submit = request.ok();
                    }
                    close = ui.button("Cancel").clicked();
                    if ui.button(if a.conflict {"Keep and refresh"} else if persist{"Keep draft"}else{"Keep in memory"}).clicked() {
                        close = true;
                        keep = true;
                    }
                }
            });
        });
        if close {
            let refresh = a.uncertain || keep;
            if !a.uncertain
                && let Err(e) = self.daily.draft(keep.then(|| json!(draft)), false)
            {
                a.error = Some(e.into());
                return;
            }
            *a = Actions::default();
            if refresh {
                self.refresh();
            }
        } else if let Some(action) = submit {
            let action_kind = if !self.device_keys.is_empty() {
                "device-action"
            } else {
                "owner-action"
            };
            let (args, packet) = if self.paired {
                (words(&["owner-event"]), action)
            } else if let Some((sent, preview)) = a.preview.take() {
                if sent != action || !preview["approval"].is_string() {
                    a.error = Some("Review the change again.".into());
                    return;
                }
                (
                    words(&[action_kind, "--confirm"]),
                    json!({"draft":action,"approval":preview["approval"]}),
                )
            } else {
                a.preparing = Some(action.clone());
                (words(&[action_kind]), json!({"draft":action}))
            };
            let data = Zeroizing::new(packet.to_string());
            if data.len() > 120000 {
                a.error = Some("The event is too large. Shorten the notes.".into());
                return;
            }
            if let Err(e) = self.daily.draft(Some(json!(draft)), a.preparing.is_none()) {
                a.error = Some(e.into());
                return;
            }
            a.running = true;
            a.error = None;
            worker.start(
                ctx,
                Job::OwnerEvent,
                if a.preparing.is_some() {
                    "Reviewing event"
                } else {
                    "Saving to your calendar"
                },
                args,
                Some(data),
            );
        }
    }
    pub fn owner_result(&mut self, result: Result<Value, String>) {
        let a = &mut self.actions;
        if !a.running {
            return;
        }
        a.running = false;
        if let Some(sent) = a.preparing.take() {
            match result {
                Ok(v)
                    if v["state"] == "prepared"
                        && v["account"] == sent["account"]
                        && v["mode"] == sent["mode"]
                        && v["approval"].is_string()
                        && v["notify"].is_array() =>
                {
                    a.preview = Some((sent, v));
                }
                Ok(v) => {
                    a.conflict = v["state"] == "conflict";
                    a.error = Some(
                        v["error"]
                            .as_str()
                            .unwrap_or("Review could not be verified.")
                            .into(),
                    );
                }
                Err(e) => a.error = Some(e),
            }
            return;
        }
        match result {
            Ok(value) if value["state"] == "saved" => {
                if let Some(d) = a.draft.as_ref() {
                    if d.control.is_none()
                        || (!d.proposing
                            && !d.cancel
                            && d.initial.as_ref().is_some_and(|v| v.from != d.values.from))
                    {
                        self.anchor = d.values.from;
                    }
                    if self.filter.as_ref().is_some_and(|s| s != &d.account) {
                        self.filter = Some(d.account.clone());
                    }
                }
                self.daily.problem = self.daily.draft(None, false).err();
                let note = match value["mode"].as_str() {
                    Some("cancel") => "Event removed.",
                    Some("respond") => "Your reply was saved.",
                    Some("propose") => "Your proposed time and tentative reply were saved.",
                    Some("create") => "Event created.",
                    _ => "Changes saved.",
                };
                *a = Actions {
                    notice: Some(note.into()),
                    ..Default::default()
                };
                self.nav.query.clear();
                self.nav.jump = true;
                self.refresh();
            }
            Ok(value) => {
                a.conflict = value["state"] == "conflict";
                a.uncertain = !a.conflict && value["state"] != "invalid";
                if !a.uncertain {
                    self.daily.problem = self
                        .daily
                        .draft(a.draft.as_ref().map(|d| json!(d)), false)
                        .err();
                }
                a.error = Some(
                    value["error"]
                        .as_str()
                        .unwrap_or("Refresh to verify the event.")
                        .into(),
                );
            }
            Err(e) => {
                a.uncertain = true;
                a.error = Some(e);
            }
        }
    }
}

impl Draft {
    fn compare(&mut self, ui: &mut Ui, latest: &Self) -> bool {
        ui.columns(2, |cols| {
            cols[0].strong("My draft");
            cols[1].strong("Latest version");
            let v = &mut self.values;
            let w = &latest.values;
            for (name, mine, theirs) in [
                ("Title", &mut v.title, &w.title),
                ("Location", &mut v.place, &w.place),
                ("Notes", &mut v.notes, &w.notes),
            ] {
                cols[0].label(format!("{name} · {mine}"));
                if cols[1].button(format!("Use {name} · {theirs}")).clicked() {
                    mine.clone_from(theirs);
                }
            }
            let time = |s: &Values| {
                format!(
                    "{} {} – {} {}{}",
                    s.from,
                    s.start,
                    s.to,
                    s.end,
                    if s.all_day { " · All day" } else { "" }
                )
            };
            cols[0].label(time(v));
            if cols[1].button(format!("Use {}", time(w))).clicked() {
                v.set_times(
                    w.from.and_time(clock(&w.start).unwrap_or_default()),
                    w.to.and_time(clock(&w.end).unwrap_or_default()),
                );
                v.all_day = w.all_day;
            }
            let status = |v: &Values| if v.busy { "Busy" } else { "Free" };
            cols[0].label(format!("Availability · {}", status(v)));
            if cols[1].button(format!("Use {}", status(w))).clicked() {
                v.busy = w.busy;
            }
            cols[0].label(format!("Privacy · {}", v.visibility));
            if cols[1]
                .button(format!("Use privacy · {}", w.visibility))
                .clicked()
            {
                v.visibility.clone_from(&w.visibility);
            }
            cols[0].label(format!("Guests · {}", self.invitees().join(", ")));
            if cols[1]
                .button(format!("Use guests · {}", latest.guests))
                .clicked()
            {
                self.guests.clone_from(&latest.guests);
                self.guest_input.clear();
            }
        });
        if self.guests != latest.guests && latest.guests != self.old_guests {
            ui.colored_label(
                Color32::DARK_RED,
                "The guest list changed. Check any invitations and cancellations before sending.",
            );
        }
        if latest.control.as_ref().is_some_and(|c| c.rich)
            && self.values.notes != latest.values.notes
        {
            muted(
                ui,
                "The latest notes contain formatting. Keep the draft to copy your text, or use the latest notes to continue.",
            );
            return false;
        }
        if self.reminder.is_some() || self.occurrences > 1 || self.conference || self.event_zone {
            muted(
                ui,
                "Check reminders, time zone, repeat and meeting settings again. These reset to the latest version.",
            );
        }
        if ui.button("Review combined draft").clicked() {
            let mut next = latest.clone();
            next.selection.clone_from(&self.selection);
            next.values.clone_from(&self.values);
            next.guests.clone_from(&self.guests);
            next.guest_input.clone_from(&self.guest_input);
            *self = next;
            return true;
        }
        false
    }
}
impl Agenda {
    pub(super) fn resume_draft(&mut self) {
        if self.actions.active() {
            return;
        }
        let Some(raw) = self.daily.pending.clone() else {
            return;
        };
        let Ok(mut draft) = serde_json::from_value::<Draft>(raw) else {
            self.daily.problem = Some("Cannot verify the saved draft.");
            return;
        };
        draft.confirm = false;
        let mut a = Actions {
            uncertain: self.daily.locked_draft,
            ..Default::default()
        };
        if a.uncertain {
            a.error =
                Some("Delivery unknown. Check the provider. This copy cannot be resent.".into());
        } else if !self.can_create()
            || !self.page.owner_accounts.contains(&draft.account)
            || self.page.owner_zone != draft.zone
            || if self.paired {
                draft.selection.is_some()
            } else {
                !self
                    .page
                    .owner_providers
                    .get(&draft.account)
                    .is_some_and(|p| {
                        p["selection"].as_str().is_some()
                            && p["selection"].as_str() == draft.selection.as_deref()
                    })
            }
        {
            a.conflict = true;
            a.error = Some("Refresh the original calendar before comparing.".into());
        } else if let Some(control) = &draft.control {
            let found = self
                .page
                .items
                .iter()
                .flat_map(|e| std::iter::once(e).chain(e.invitations.iter()))
                .find(|e| {
                    e.endpoint.as_ref() == Some(&draft.account)
                        && e.details
                            .as_ref()
                            .and_then(|d| d.control.as_ref())
                            .is_some_and(|c| c.event == control.event && c.kind == control.kind)
                });
            match found.and_then(|e| Draft::existing(e, &draft.zone, None)) {
                None => {
                    a.conflict = true;
                    a.error=Some("Original unavailable. Check for a move, cancellation or permission change.".into());
                }
                Some(mut latest) if latest.control.as_ref().unwrap().proof != control.proof => {
                    if draft.response.is_some()
                        || draft.cancel
                        || latest.switch_zone(draft.display).is_err()
                    {
                        a.conflict = true;
                        a.error=Some("Event changed. Review the original before confirming this action again.".into());
                    } else {
                        // Rebase untouched fields automatically. Only an actual local edit
                        // may replace a value the provider changed while we were offline.
                        if let Some(base) = draft.initial.as_ref() {
                            let v = &mut draft.values;
                            let w = &latest.values;
                            if base.title == v.title {
                                v.title.clone_from(&w.title);
                            }
                            if base.place == v.place {
                                v.place.clone_from(&w.place);
                            }
                            if base.notes == v.notes {
                                v.notes.clone_from(&w.notes);
                            }
                            if base.busy == v.busy {
                                v.busy = w.busy;
                            }
                            if base.visibility == v.visibility {
                                v.visibility.clone_from(&w.visibility);
                            }
                            if draft.guests == draft.old_guests {
                                draft.guests.clone_from(&latest.guests);
                            }
                            if base.interval() == v.interval() && base.all_day == v.all_day {
                                v.from = w.from;
                                v.to = w.to;
                                v.start.clone_from(&w.start);
                                v.end.clone_from(&w.end);
                                v.all_day = w.all_day;
                            }
                        }
                        a.latest = Some(latest);
                    }
                }
                _ => (),
            }
        }
        a.draft = Some(draft);
        self.actions = a;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_ui::Screen;
    const ACCOUNT: &str = "first@example.invalid";

    fn screen() -> Screen {
        let mut s = Screen::new();
        s.frame(None, |ui, _| view::style(ui.ctx()));
        s
    }

    fn live_surface(role: &str) -> Agenda {
        let mut a = Agenda::default();
        a.open_today(&json!({"local_workers":[{"kind":"paired"}]}));
        // Model a paired read after zone discovery. One display day can
        // require two dates on the source calendar.
        a.source_zone = Some(chrono_tz::America::New_York);
        let today = a.anchor;
        let (first, days) = a.read_range();
        let q = format!("false-true-false-{first}-{days}");
        a.requested = q.clone();
        a.accept(
            &q,
            Ok(
                json!({"from":first.to_string(),"days":days,"invented":false,
            "owner_accounts":[ACCOUNT,"other@example.invalid"],"owner_zone":"America/New_York",
            "items":[{"id":"row","title":"Concert","calendar":ACCOUNT,"endpoint":ACCOUNT,
            "all_day":true,"start":today.to_string(),"end":(today+Days::new(1)).to_string(),
            "evidence":"original","details":{"notes":"Piano","repeating":true,
            "control":{"kind":role,"event":"the-chosen-instance","proof":"opaque-proof",
            "start":format!("{today} 00:00"),"end":format!("{} 00:00",today+Days::new(1)),
            "shared":true,"rich":false}}}]}),
            ),
        );
        a
    }
    fn frame(s: &mut Screen, a: &mut Agenda, click: Option<&str>) {
        s.frame(click, |ui, w| a.ui(ui, w, false, true));
        s.frame(None, |ui, w| a.ui(ui, w, false, true));
    }

    #[test]
    fn one_click_editor_and_account_explicit_create() {
        let mut a = live_surface("edit");
        let mut s = screen();
        frame(&mut s, &mut a, None);
        assert!(s.has("Edit event"));
        frame(&mut s, &mut a, Some("Edit event"));
        assert!(s.has("This occurrence only"));
        assert!(s.has("Save and notify guests"));
        let draft = a.actions.draft.as_mut().unwrap();
        assert!(draft.request().is_err());
        draft.values.place = "Room two".into();
        let request = draft.request().unwrap();
        assert_eq!(request["changes"], json!({"place":"Room two"}));
        assert_eq!(request["event"], "the-chosen-instance");
        frame(&mut s, &mut a, None);
        frame(&mut s, &mut a, Some("Cancel"));
        assert!(!a.actions.active());
        assert!(s.worker.pending.is_empty());
        frame(&mut s, &mut a, Some("+ New event"));
        assert!(s.has("Event title") || s.has("New event"));
        assert!(s.has("Create event"));
        let draft = a.actions.draft.as_mut().unwrap();
        draft.values.title = "New concert".into();
        draft.values.all_day = true;
        draft.values.to = draft.values.from;
        let req = draft.request().unwrap();
        assert_eq!(req["notify"], false);
        assert_eq!(req["account"], ACCOUNT);
        assert_eq!(req["nonce"], draft.request().unwrap()["nonce"]);
        assert_eq!(
            req["changes"]["when"]["end"],
            format!("{} 00:00", draft.values.from + Days::new(1))
        );
        draft.guests = "friend@example.invalid".into();
        assert_eq!(draft.request().unwrap()["notify"], true);
        assert_eq!(draft.submit_label(), "Create and send invitations");
        assert!(s.worker.pending.is_empty());
    }

    #[test]
    fn response_is_explicit_account_specific_and_never_in_arguments() {
        let mut s = screen();
        let mut a = live_surface("respond");
        frame(&mut s, &mut a, None);
        assert!(!s.has("Edit event"));
        for (label, state) in [
            ("Maybe", "tentative"),
            ("No", "declined"),
            ("Yes", "accepted"),
        ] {
            frame(&mut s, &mut a, Some(label));
            assert!(s.has("Reply to invitation"));
            assert!(s.worker.pending.is_empty());
            let request = a.actions.draft.as_ref().unwrap().request().unwrap();
            assert_eq!(
                request,
                json!({"mode":"respond","event":"the-chosen-instance","account":ACCOUNT,
            "proof":"opaque-proof","response":state,"notify":true,"zone":"America/New_York"})
            );
            if label != "Yes" {
                frame(&mut s, &mut a, Some("Cancel"));
            }
        }
        frame(&mut s, &mut a, Some("Send Yes"));
        assert_eq!(
            s.worker.last_args.as_ref().unwrap(),
            &words(&["owner-event"])
        );
        assert!(a.actions.running);
        a.owner_result(Ok(
            json!({"state":"uncertain","error":"Check before retrying"}),
        ));
        assert!(a.actions.uncertain);
        assert!(a.actions.draft.is_some());
    }

    #[test]
    fn no_original_controls_on_samples_or_reservations() {
        let mut a = live_surface("edit");
        a.page.items[0].standalone_copy = true;
        let mut s = screen();
        frame(&mut s, &mut a, None);
        assert!(!s.has("Edit event"));
        assert!(!s.has("RSVP"));
        a.switch(true);
        assert!(!a.can_create());
        assert!(!a.actions.active());
    }

    #[test]
    fn grid_time_creates_a_draft_and_converts_once_at_the_boundary() {
        let mut a = live_surface("edit");
        a.zones.primary = Some(chrono_tz::Asia::Kathmandu);
        let day = example_date();
        let t = Axis::new(day, a.display_zone()).at(9 * 60 + 15);
        a.begin_at(Some(t));
        let d = a.actions.draft.as_mut().unwrap();
        assert_eq!(d.values.start, "09:15");
        assert_eq!(d.values.end, "09:45");
        assert!(d.request().is_err());
        d.values.title = "Rehearsal".into();
        let req = d.request().unwrap();
        assert_eq!(req["zone"], "America/New_York");
        assert_eq!(req["changes"]["when"]["start"], "2027-03-15 23:30");
        assert_eq!(req["changes"]["when"]["end"], "2027-03-16 00:00");
        d.switch_zone(chrono_tz::Europe::London).unwrap();
        assert_eq!(d.values.start, "03:30");
        assert_eq!(req, d.request().unwrap());
        d.initial = Some(d.values.clone());
        d.switch_zone(chrono_tz::Asia::Tokyo).unwrap();
        d.values.place = "Room three".into();
        assert_eq!(
            d.request().unwrap()["changes"],
            json!({"place":"Room three"})
        );
    }

    #[test]
    fn restored_edit_requires_matching_identity_and_compares_a_new_revision() {
        let mut a = live_surface("edit");
        let mut d = Draft::existing(&a.page.items[0], &a.page.owner_zone, None).unwrap();
        d.values.title = "My version".into();
        a.daily.draft(Some(json!(d)), false).unwrap();
        a.page.items[0].title = "Latest".into();
        a.page.items[0].location = Some("New location".into());
        a.page.items[0]
            .details
            .as_mut()
            .unwrap()
            .control
            .as_mut()
            .unwrap()
            .proof = "new proof".into();
        a.resume_draft();
        assert_eq!(a.actions.latest.as_ref().unwrap().values.title, "Latest");
        let mut s = screen();
        frame(&mut s, &mut a, None);
        assert!(s.has("My draft") && s.has("Latest version"));
        frame(&mut s, &mut a, Some("Review combined draft"));
        assert!(a.actions.latest.is_none());
        assert_eq!(
            a.actions.draft.as_ref().unwrap().request().unwrap()["changes"],
            json!({"title":"My version"})
        );
        assert_eq!(
            a.actions.draft.as_ref().unwrap().request().unwrap()["proof"],
            "new proof"
        );
        assert!(s.worker.pending.is_empty());
        a.actions = Actions::default();
        a.page.owner_accounts.clear();
        a.resume_draft();
        assert!(a.actions.conflict);
    }

    #[test]
    fn interrupted_reply_is_view_only_and_offline_views_cannot_write() {
        let mut a = live_surface("respond");
        let d = Draft::existing(&a.page.items[0], &a.page.owner_zone, Some("accepted")).unwrap();
        a.daily.draft(Some(json!(d)), true).unwrap();
        a.resume_draft();
        let mut s = screen();
        frame(&mut s, &mut a, None);
        assert!(a.actions.uncertain && !s.has("Send Yes"));
        assert!(s.worker.pending.is_empty());
        a.daily.offline = true;
        assert!(!a.can_create());
    }

    #[test]
    fn guest_search_edits_only_addresses_in_new_and_existing_meetings() {
        let page = live_surface("edit").page;
        let mut edit = Draft::existing(&page.items[0], &page.owner_zone, None).unwrap();
        edit.old_guests = "old@example.invalid".into();
        edit.guests = edit.old_guests.clone();
        let mut new = Draft::new(
            ACCOUNT.into(),
            "UTC".into(),
            example_date(),
            chrono_tz::UTC,
            None,
        )
        .unwrap();
        new.values.title = "Group workshop".into();
        for draft in [&mut new, &mut edit] {
            for invalid in ["Av", ACCOUNT, "one@example.invalid, ONE@example.invalid"] {
                draft.guest_input = invalid.into();
                assert!(draft.request().is_err());
            }
            draft.guest_input = "avery@example.invalid".into();
            let req = draft.request().unwrap();
            assert_eq!(req["notify"], true);
            assert!(req.get("guest_input").is_none());
            if draft.control.is_some() {
                assert_eq!(
                    req["changes"],
                    json!({"guests":["old@example.invalid","avery@example.invalid"]})
                );
            } else {
                assert_eq!(req["guests"], json!(["avery@example.invalid"]));
            }
        }
        let mut saved = json!(edit);
        saved.as_object_mut().unwrap().remove("guest_input");
        let restored: Draft = serde_json::from_value(saved).unwrap();
        assert_eq!(restored.invitees(), vec!["old@example.invalid"]);
    }

    #[test]
    fn cancellation_and_guest_updates_require_distinct_actions() {
        let a = live_surface("edit");
        let mut d = Draft::existing(&a.page.items[0], &a.page.owner_zone, None).unwrap();
        d.guests = "new@example.invalid".into();
        let req = d.request().unwrap();
        assert_eq!(req["changes"], json!({"guests":["new@example.invalid"]}));
        d.cancel = true;
        assert!(d.request().is_err());
        d.confirm = true;
        let req = d.request().unwrap();
        assert_eq!(req["mode"], "cancel");
        assert_eq!(req["changes"], json!({"confirm":true}));
        assert_eq!(req["notify"], true);
    }

    #[test]
    fn standalone_actions_preview_before_confirmation_and_invalidate_after_edit() {
        let mut a = live_surface("edit");
        a.paired = false;
        a.page.owner_providers.insert(
            ACCOUNT.into(),
            json!({"kind":"google","selection":"verified"}),
        );
        a.begin_event();
        a.actions.draft.as_mut().unwrap().values.title = "New event".into();
        let mut screen = screen();
        let render = |screen: &mut Screen, a: &mut Agenda, click: Option<&str>| {
            screen.frame(click, |ui, w| a.owner_sheet(ui.ctx(), w));
        };
        for click in [None, None, Some("Review change")] {
            render(&mut screen, &mut a, click);
        }
        assert_eq!(
            screen.worker.last_args.as_ref().unwrap(),
            &words(&["owner-action"])
        );
        let preview = json!({"state":"prepared","account":ACCOUNT,"mode":"create","approval":"one-use","notify":[],"provider":"google"});
        screen.worker.pending.remove(&Job::OwnerEvent);
        a.owner_result(Ok(preview.clone()));
        render(&mut screen, &mut a, None);
        assert!(screen.has("Create event") && !a.daily.locked_draft);
        a.actions.draft.as_mut().unwrap().values.title = "Different event".into();
        render(&mut screen, &mut a, None);
        assert!(screen.has("Review change") && a.actions.preview.is_none());
        render(&mut screen, &mut a, Some("Review change"));
        screen.worker.pending.remove(&Job::OwnerEvent);
        a.owner_result(Ok(preview));
        render(&mut screen, &mut a, None);
        render(&mut screen, &mut a, Some("Create event"));
        assert_eq!(
            screen.worker.last_args.as_ref().unwrap(),
            &words(&["owner-action", "--confirm"])
        );
        assert!(a.daily.locked_draft);
        a.owner_result(Err("Lost reply".into()));
        assert!(a.actions.uncertain && a.actions.preview.is_none());
    }
    #[test]
    fn standalone_proposal_has_separate_recipient_and_tentative_response_confirmation() {
        let mut a = live_surface("respond");
        a.paired = false;
        let (first, days) = a.read_range();
        a.requested = format!("false-false-false-{first}-{days}");
        a.page.owner_providers.insert(
            ACCOUNT.into(),
            json!({"kind":"outlook","identity":ACCOUNT,"selection":"selected"}),
        );
        let event = &mut a.page.items[0];
        event.organizer = Some("host@example.invalid".into());
        event.all_day = false;
        event.start = format!("{}T09:00:00-05:00", a.anchor);
        event.end = format!("{}T10:00:00-05:00", a.anchor);
        let details = event.details.as_mut().unwrap();
        details.repeating = false;
        let control = details.control.as_mut().unwrap();
        control.can_propose = true;
        control.start = format!("{} 09:00", a.anchor);
        control.end = format!("{} 10:00", a.anchor);
        let mut s = screen();
        for click in [None, None, Some("Propose time"), None] {
            s.frame(click, |ui, w| a.ui(ui, w, true, false));
        }
        assert!(s.has("Propose a new time") && s.has("host@example.invalid"));
        assert!(s.has("without storage"));
        let draft = a.actions.draft.as_mut().unwrap();
        assert!(draft.request().is_err());
        draft.values.start = "11:00".into();
        draft.values.end = "12:00".into();
        let r = draft.request().unwrap();
        assert_eq!(r["mode"], "propose");
        assert_eq!(r["response"], "tentative");
        assert_eq!(r["changes"].as_object().unwrap().len(), 1);
        assert_eq!(r["notify"], true);
        assert_eq!(draft.submit_label(), "Send proposal and Maybe");
        assert!(s.worker.pending.is_empty());
        draft.control.as_mut().unwrap().can_propose = false;
        assert!(draft.request().is_err());
    }
    #[test]
    fn repeat_and_conference_preview_binds_time_zone_and_preserves_opaque_notes() {
        let mut a = live_surface("edit");
        a.paired = false;
        a.page.owner_providers.insert(
            ACCOUNT.into(),
            json!({"kind":"google","selection":"selected","conference":true}),
        );
        a.begin_event();
        let mut s = screen();
        s.frame(None, |ui, w| a.owner_sheet(ui.ctx(), w));
        s.frame(None, |ui, w| a.owner_sheet(ui.ctx(), w));
        assert!(s.has("Add a Google Meet call") && s.has("Weekly"));
        s.frame(Some("Weekly"), |ui, w| a.owner_sheet(ui.ctx(), w));
        s.frame(Some("Add a Google Meet call"), |ui, w| {
            a.owner_sheet(ui.ctx(), w)
        });
        let draft = a.actions.draft.as_mut().unwrap();
        draft.values.title = "Twice".into();
        draft.values.from = example_date();
        draft.values.to = example_date();
        draft.values.start = "09:00".into();
        draft.values.end = "10:00".into();
        draft.display = chrono_tz::Asia::Kathmandu;
        let req = draft.request().unwrap();
        assert_eq!(
            req["changes"]["repeat"],
            json!({"frequency":"weekly","count":2})
        );
        assert_eq!(req["changes"]["event_zone"], "Asia/Kathmandu");
        assert_eq!(req["changes"]["conference"], true);
        assert_eq!(req["changes"]["when"]["start"], "2027-03-16 09:00");
        let mut old = Draft::existing(&a.page.items[0], &a.page.owner_zone, None).unwrap();
        old.control.as_mut().unwrap().rich = true;
        old.guests = "new@example.invalid".into();
        assert_eq!(
            old.request().unwrap()["changes"],
            json!({"guests":["new@example.invalid"]})
        );
        old.occurrences = 2;
        assert!(old.request().is_err());
    }
    #[test]
    fn restored_conflict_never_overwrites_remote_guest_changes_and_role_revocation() {
        let mut a = live_surface("edit");
        let mut d = Draft::existing(&a.page.items[0], &a.page.owner_zone, None).unwrap();
        d.values.title = "My title".into();
        d.values.busy = false;
        a.daily.draft(Some(json!(d)), false).unwrap();
        let data = a.page.items[0].details.as_mut().unwrap();
        data.guests
            .push(serde_json::from_value(json!({"email":"new@example.invalid"})).unwrap());
        data.control.as_mut().unwrap().proof = "changed".into();
        a.page.items[0].privacy = Some("private".into());
        a.resume_draft();
        let draft = a.actions.draft.as_ref().unwrap();
        assert_eq!(draft.guests, "new@example.invalid");
        assert_eq!(draft.values.visibility, "private");
        assert!(!draft.values.busy);
        let mut s = screen();
        frame(&mut s, &mut a, None);
        frame(&mut s, &mut a, Some("Review combined draft"));
        let draft = a.actions.draft.as_ref().unwrap();
        assert_eq!(
            draft.request().unwrap()["changes"],
            json!({"title":"My title","busy":false})
        );
        a.actions = Actions::default();
        a.paired = false;
        a.page
            .owner_providers
            .insert(ACCOUNT.into(), json!({"selection":"different"}));
        a.resume_draft();
        assert!(a.actions.conflict);
    }
    #[test]
    fn refresh_tokens_never_enter_cached_pages_or_command_arguments() {
        let mut a = live_surface("edit");
        a.paired = false;
        a.page
            .refresh_cursors
            .insert("scope".into(), "sensitive-cursor".into());
        assert!(!json!(a.page).to_string().contains("sensitive-cursor"));
        let mut s = screen();
        a.refresh();
        s.frame(None, |ui, w| a.load(ui.ctx(), w));
        let args = s.worker.last_args.unwrap();
        assert!(args.contains(&"--track-changes".to_owned()));
        assert!(!args.iter().any(|arg| arg.contains("sensitive-cursor")));
    }
    #[test]
    fn invalid_and_ambiguous_times_never_get_silently_shifted() {
        let mut d = Draft::new(
            ACCOUNT.into(),
            "America/New_York".into(),
            example_date(),
            chrono_tz::UTC,
            None,
        )
        .unwrap();
        d.values.title = "Piano".into();
        d.values.from = "2027-11-07".parse().unwrap();
        d.values.to = d.values.from;
        d.values.start = "05:30".into();
        d.values.end = "07:30".into();
        assert!(d.request().unwrap_err().contains("repeat"));
        d.display = chrono_tz::America::New_York;
        d.values.from = "2027-03-14".parse().unwrap();
        d.values.to = d.values.from;
        d.values.start = "02:15".into();
        assert!(d.request().unwrap_err().contains("skip"));
        d.values.all_day = true;
        assert_eq!(
            d.request().unwrap()["changes"]["when"]["end"],
            "2027-03-15 00:00"
        );
    }
}
