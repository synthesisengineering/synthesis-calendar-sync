use crate::client::{Job, Worker, words};
use crate::view::{self, muted};
#[cfg(test)]
use chrono::Local;
use chrono::{DateTime, Datelike, Days, NaiveDate, Timelike, Utc};
use chrono_tz::Tz;
use zones::{Axis, Zones};
#[path = "zones.rs"]
mod zones;
use eframe::egui::{self, Align2, Color32, FontId, Rect, RichText, Sense, Stroke, Ui, Vec2};
use serde::Deserialize;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

#[path = "calendar_ui.rs"]
mod calendar_ui;
use calendar_ui::{Details, Navigation};
#[path = "daily.rs"]
mod daily;
#[path = "owner_editor.rs"]
mod owner_editor;
#[path = "review.rs"]
mod review;
pub(crate) use review::valid_review_snapshot;
#[cfg(all(target_os = "macos", feature = "mac-app-store"))]
#[path = "store_selection.rs"]
mod store_selection;
#[cfg(target_os = "macos")]
pub(crate) fn check_review_sync() -> Result<String, String> {
    review::check_sync()
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, Deserialize)]
pub(crate) enum Mode {
    Day,
    Week,
    Month,
    Agenda,
}

#[derive(Clone, Deserialize, serde::Serialize)]
struct CopyBlock {
    #[serde(default)]
    privacy: Option<String>,
    #[serde(default)]
    evidence: Option<String>,
    #[serde(default)]
    creator: Option<String>,
    #[serde(default)]
    organizer: Option<String>,
    #[serde(default)]
    coverage: Option<String>,
    #[serde(default)]
    checked_at: Option<String>,
    #[serde(default)]
    verified: bool,
    #[serde(default)]
    busy: Option<bool>,
    id: String,
    endpoint: String,
    calendar: String,
    title: String,
    start: String,
    end: String,
    #[serde(default)]
    all_day: bool,
}

#[derive(Clone, Deserialize, serde::Serialize)]
struct Event {
    #[serde(default)]
    review: Value,
    #[serde(default, skip_serializing)]
    occurrence: Option<String>,
    #[serde(default)]
    declined: bool,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    invitations: Vec<Event>,
    #[serde(default)]
    response: Option<String>,
    #[serde(default)]
    location: Option<String>,
    #[serde(default)]
    details: Option<Details>,
    #[serde(default)]
    organizer: Option<String>,
    #[serde(default)]
    busy: Option<bool>,
    #[serde(default)]
    privacy: Option<String>,
    #[serde(default)]
    video: Option<String>,
    #[serde(default)]
    evidence: Option<String>,
    id: String,
    calendar: String,
    title: String,
    start: String,
    end: String,
    #[serde(default)]
    all_day: bool,
    #[serde(default)]
    copies: Vec<CopyBlock>,
    #[serde(default)]
    standalone_copy: bool,
    #[serde(default)]
    editable: bool,
    open_url: Option<String>,
    endpoint: Option<String>,
    remote_id: Option<String>,
    revision: Option<String>,
}

#[derive(Default, Deserialize, serde::Serialize)]
struct Page {
    // Only the live process holds the provider cursors. Never cache or export.
    #[serde(default, skip_serializing)]
    refresh_cursors: BTreeMap<String, String>,
    #[serde(default, skip_serializing)]
    review_queue: Value,
    #[serde(default)]
    owner_accounts: Vec<String>,
    #[serde(default)]
    owner_providers: BTreeMap<String, Value>,
    #[serde(default)]
    owner_zone: String,
    #[serde(default)]
    calendars: BTreeMap<String, String>,
    #[serde(default)]
    projection: Value,
    items: Vec<Event>,
    #[cfg(target_os = "macos")]
    #[serde(default)]
    coverage: Vec<Coverage>,
    #[cfg(target_os = "macos")]
    #[serde(default)]
    unconfirmed_matches: usize,
    #[cfg(target_os = "macos")]
    #[serde(default)]
    linked_blocks: usize,
    #[serde(default)]
    missing_receipts: bool,
    #[serde(default)]
    errors: Vec<Value>,
}

#[cfg(target_os = "macos")]
#[derive(Deserialize, serde::Serialize)]
struct Coverage {
    key: String,
    busy: usize,
    covered: usize,
    partial: usize,
    missing: usize,
}

#[cfg(target_os = "macos")]
#[derive(Default)]
struct DeviceSelection {
    match_local: bool,
    pending_match: bool,
    names: BTreeMap<String, String>,
    chosen: std::collections::BTreeSet<String>,
    error: Option<String>,
}

fn calendar_view<'a>(items: &'a [Event], selected: Option<&str>) -> Vec<Cow<'a, Event>> {
    let Some(calendar) = selected else {
        return items.iter().map(Cow::Borrowed).collect();
    };
    let mut rows = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for event in items
        .iter()
        .flat_map(|e| std::iter::once(e).chain(e.invitations.iter()))
    {
        if event.endpoint.as_deref() == Some(calendar) {
            let mut own = event.clone();
            own.copies.clear();
            own.invitations.clear();
            rows.push(Cow::Owned(own));
        }
        for copy in event.copies.iter().filter(|copy| copy.endpoint == calendar) {
            if !seen.insert((&copy.endpoint, &copy.id)) {
                continue;
            }
            rows.push(Cow::Owned(Event {
                occurrence: None,
                declined: false,
                status: None,
                invitations: vec![],
                review: Value::Null,
                evidence: copy.evidence.clone(),
                response: None,
                location: None,
                details: None,
                organizer: copy.organizer.clone(),
                busy: copy.busy,
                privacy: copy.privacy.clone(),
                video: None,
                id: copy.id.clone(),
                calendar: copy.calendar.clone(),
                title: copy.title.clone(),
                start: copy.start.clone(),
                end: copy.end.clone(),
                all_day: copy.all_day,
                copies: Vec::new(),
                standalone_copy: true,
                editable: false,
                endpoint: Some(copy.endpoint.clone()),
                open_url: None,
                remote_id: None,
                revision: None,
            }));
        }
    }
    rows
}

pub struct Agenda {
    review: review::Inbox,
    #[cfg(target_os = "macos")]
    guest_health: crate::guest_picker::GuestHealth,
    daily: daily::Daily,
    pub sample: bool,
    story: bool,
    paired: bool,
    show_all: bool,
    pub projection: crate::projection::Projection,
    #[cfg(target_os = "macos")]
    device: DeviceSelection,
    device_keys: Vec<String>,
    anchor: NaiveDate,
    mode: Mode,
    zones: Zones,
    system: Tz,
    zone_check: Instant,
    last_today: NaiveDate,
    source_zone: Option<Tz>,
    discovering: bool,
    requested: String,
    loaded: bool,
    last_read: Option<Instant>,
    pub error: Option<String>,
    page: Page,
    filter: Option<String>,
    selection: Option<(String, String)>,
    nav: Navigation,
    new_title: Option<String>,
    rename_error: Option<String>,
    actions: owner_editor::Actions,
}

fn example_date() -> NaiveDate {
    NaiveDate::from_ymd_opt(2027, 3, 16).expect("valid sample date")
}

impl Default for Agenda {
    fn default() -> Self {
        Self::initial(None)
    }
}

impl Agenda {
    pub fn initial(sample_mode: Option<Mode>) -> Self {
        let sample = sample_mode.is_some();
        let zones = if sample {
            Zones::default()
        } else {
            Zones::read()
        };
        let system = Zones::system();
        let today = Utc::now()
            .with_timezone(&zones.display(system))
            .date_naive();
        let mut daily = daily::Daily::default();
        let mode = sample_mode.unwrap_or_else(|| daily.restore());
        Self {
            review: Default::default(),
            #[cfg(target_os = "macos")]
            guest_health: Default::default(),
            daily,
            sample,
            story: false,
            paired: false,
            show_all: false,
            projection: Default::default(),
            #[cfg(target_os = "macos")]
            device: DeviceSelection::default(),
            device_keys: vec![],
            anchor: if sample { example_date() } else { today },
            zones,
            system,
            zone_check: Instant::now(),
            last_today: today,
            source_zone: None,
            discovering: false,
            mode,
            requested: String::new(),
            loaded: false,
            last_read: None,
            error: None,
            page: Page::default(),
            filter: None,
            selection: None,
            nav: Navigation::default(),
            new_title: None,
            rename_error: None,
            actions: Default::default(),
        }
    }
}

impl Agenda {
    #[cfg(target_os = "macos")]
    pub(crate) fn guest_health(&mut self, ui: &mut Ui) {
        if self.loaded && !self.sample && !self.story && self.error.is_none() {
            self.guest_health
                .show(ui, &self.page.owner_accounts, &self.page.owner_providers);
        }
    }

    pub fn display_options(&self, ctx: &egui::Context) {
        self.daily.display(ctx);
    }
    pub fn has_local_draft(&self) -> bool {
        self.actions.active() || self.daily.pending.is_some()
    }

    pub fn open_today(&mut self, status: &Value) {
        self.switch(false);
        self.paired = crate::health::paired(status).is_some();
    }

    #[cfg(all(target_os = "macos", feature = "mac-app-store"))]
    pub fn restore_store_selection(&mut self) {
        self.device_keys = store_selection::restore();
        self.device.chosen = self.device_keys.iter().cloned().collect();
    }
    #[cfg(target_os = "macos")]
    fn remember_device(&mut self, keys: &[String]) -> bool {
        #[cfg(feature = "mac-app-store")]
        if !cfg!(test) && store_selection::remember(keys).is_err() {
            self.device.error =
                Some("Could not save this selection. Check available space and try again.".into());
            return false;
        }
        let _ = keys;
        true
    }

    pub fn refresh(&mut self) {
        self.daily.invalidate_reminders();
        self.requested.clear();
        self.selection = None;
        self.new_title = None;
    }
    pub fn switch(&mut self, sample: bool) {
        self.actions = Default::default();
        self.review = Default::default();
        #[cfg(target_os = "macos")]
        {
            self.guest_health = Default::default();
        }
        self.daily = Default::default();
        self.device_keys.clear();
        self.sample = sample;
        self.zones = if sample {
            Zones::default()
        } else {
            Zones::read()
        };
        self.system = Zones::system();
        self.source_zone = None;
        self.discovering = false;
        self.last_today = self.today();
        self.mode = if sample {
            Mode::Day
        } else {
            self.daily.restore()
        };
        self.loaded = false;
        self.last_read = None;
        self.error = None;
        self.story = false;
        self.paired = false;
        self.show_all = false;
        self.page = Page::default();
        self.selection = None;
        self.new_title = None;
        self.projection = Default::default();
        self.anchor = if sample { example_date() } else { self.today() };
        self.filter = None;
        self.nav = Navigation::default();
        self.requested.clear();
    }

    fn display_zone(&self) -> Tz {
        self.zones.display(self.system)
    }
    fn today(&self) -> NaiveDate {
        Utc::now().with_timezone(&self.display_zone()).date_naive()
    }
    fn source_today(&self) -> NaiveDate {
        Utc::now()
            .with_timezone(&self.source_zone.unwrap_or(self.system))
            .date_naive()
    }
    fn read_range(&self) -> (NaiveDate, u64) {
        let (day, count) = self.range();
        if self.sample {
            return (day, count);
        }
        zones::read_dates(
            day,
            count,
            self.display_zone(),
            self.source_zone.unwrap_or(self.system),
            None,
        )
    }
    fn range(&self) -> (NaiveDate, u64) {
        match self.mode {
            Mode::Day => (self.anchor, 1),
            Mode::Week => (
                self.anchor - Days::new(self.anchor.weekday().num_days_from_monday().into()),
                7,
            ),
            Mode::Month => calendar_ui::month_range(self.anchor),
            Mode::Agenda => (self.anchor, 7),
        }
    }

    // Match the selected calendars once each. A matching set alone hides duplicate
    // rows, missing keys and events returned for a different account.
    fn matches_device_read(&self, reply: &Value, days: u64) -> bool {
        let Some(coverage) = reply["coverage"].as_array() else {
            return false;
        };
        let mut keys: std::collections::BTreeSet<_> =
            self.device_keys.iter().map(String::as_str).collect();
        reply["read_only"] == true
            && reply["missing_receipts"].is_boolean()
            && reply["days"] == days
            && !keys.is_empty()
            && !keys.contains("")
            && keys.len() == self.device_keys.len()
            && reply["items"].as_array().is_some_and(|items| {
                let selected =
                    |e: &Value| e["endpoint"].as_str().is_some_and(|key| keys.contains(key));
                items.iter().all(|event| {
                    selected(event)
                        && view::list(event, "copies").iter().all(selected)
                        && view::list(event, "invitations").iter().all(selected)
                })
            })
            && coverage
                .iter()
                .all(|row| row["key"].as_str().is_some_and(|key| keys.remove(key)))
            && keys.is_empty()
    }

    pub fn accept(&mut self, request: &str, value: Result<Value, String>) {
        if self.daily.offline || request != self.requested {
            return;
        }
        self.loaded = true;
        self.last_read = Some(Instant::now());
        let example = self.sample && value.as_ref().is_ok_and(|v| v["invented"] == true);
        let result: Result<Page, String> = value.and_then(|v| {
            if self.has_device_selection() && !self.matches_device_read(&v, self.read_range().1) {
                return Err("Couldn’t verify the selected calendars on this Mac. Refresh the calendar list and try again.".into());
            }
            if self.paired {
                let (start, days) = if self.discovering {
                    let tz = v["owner_zone"]
                        .as_str()
                        .and_then(|s| s.parse::<Tz>().ok())
                        .ok_or("The calendar did not report its time zone.")?;
                    (Utc::now().with_timezone(&tz).date_naive(), 1)
                } else {
                    self.read_range()
                };
                if v["invented"] != false || v["from"] != start.to_string() || v["days"] != days {
                    return Err(
                        "The calendar didn’t return the requested live dates. Please retry.".into(),
                    );
                }
            }
            serde_json::from_value(v)
                .map_err(|_| "This command returned an unreadable owner calendar.".into())
        });
        match result {
            Ok(mut page) => {
                if example {
                    calendar_ui::example_guests(&mut page.items);
                }
                if self.paired && self.page.items.is_empty() {
                    eprintln!(
                        "Paired calendar loaded for {} · {} rows · {} warnings",
                        self.anchor,
                        page.items.len(),
                        page.errors.len()
                    );
                }
                if self.paired {
                    self.source_zone = page.owner_zone.parse().ok();
                    if self.discovering {
                        self.discovering = false;
                        let (first, days) = self.read_range();
                        if days != 1 || first != self.source_today() {
                            self.loaded = false;
                            self.requested.clear();
                            return;
                        }
                        self.requested = format!("false-true-false-{first}-{days}");
                    }
                }
                self.review
                    .ingest(&page, self.paired, self.sample, self.has_device_selection());
                self.page = page;
                if !self.sample && self.page.errors.is_empty() {
                    self.daily.bind(&self.page, self.paired, &self.device_keys);
                    self.seed_reminders(Utc::now());
                }
                self.daily.checked =
                    (!self.sample && self.page.errors.is_empty()).then(|| Utc::now().timestamp());
                if let Some(checked) = self.daily.checked {
                    self.daily.save_page(
                        &self.page,
                        self.anchor,
                        self.mode,
                        self.display_zone(),
                        self.paired,
                        checked,
                    );
                }
                self.error = None;
            }
            Err(message) => {
                self.error = Some(message);
                if !self.sample {
                    self.review.read_failed();
                }
            }
        }
    }

    pub fn checked(&self) -> Result<bool, String> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        if self.loaded && self.page.items.is_empty() {
            return Err("The sample reader returned no calendar events.".into());
        }
        Ok(self.loaded)
    }

    pub fn renamed(&mut self, result: Result<Value, String>) {
        match result {
            Ok(_) => {
                self.new_title = None;
                self.rename_error = None;
                self.daily.invalidate_reminders();
                self.requested.clear();
            }
            Err(message) => self.rename_error = Some(message),
        }
    }

    fn load(&mut self, ctx: &egui::Context, worker: &mut Worker) {
        self.read_agenda(ctx, worker, false);
    }

    fn read_agenda(&mut self, ctx: &egui::Context, worker: &mut Worker, retry: bool) {
        let (first, days) = self.read_range();
        let mut key = format!(
            "{}-{}-{}-{first}-{days}",
            self.sample, self.paired, self.story
        );
        if !self.device_keys.is_empty() {
            key.push_str(&self.device_keys.join(","));
            #[cfg(target_os = "macos")]
            if self.device.match_local {
                key.push_str("-linked");
            }
        }
        let mut previous = None;
        if self.requested == key {
            if self.sample
                || !self.loaded
                || self.new_title.is_some()
                || self.actions.active()
                || worker.pending.contains_key(&Job::Agenda(key.clone()))
                // A failed read may be a permission prompt. Never replay it unattended.
                || (!retry && (self.error.is_some()
                || !self.page.errors.is_empty()
                || !self.last_read.is_some_and(|read|read.elapsed()>=Duration::from_secs(300))))
            {
                return;
            }
            // Keep the displayed day and selection through a background read.
        } else if retry {
            // A day or account switch owns the next read. Never clear a draft here.
            return;
        } else {
            self.loaded = false;
            self.daily.checked = None;
            self.error = None;
            previous = Some(std::mem::take(&mut self.page.refresh_cursors));
            self.page = Page::default();
            self.selection = None;
            self.new_title = None;
            self.rename_error = None;
            self.requested.clone_from(&key);
        }
        self.discovering = self.paired && self.source_zone.is_none();
        let cursors = previous.as_ref().unwrap_or(&self.page.refresh_cursors);
        let (args, input) = self.agenda_query(first, days, Some(cursors));
        worker.start(
            ctx,
            Job::Agenda(key),
            "Reading calendar events",
            args,
            input,
        );
    }

    fn agenda_query(
        &self,
        first: NaiveDate,
        days: u64,
        cursors: Option<&BTreeMap<String, String>>,
    ) -> (Vec<String>, Option<Zeroizing<String>>) {
        if self.paired {
            let request = if self.discovering && cursors.is_some() {
                json!({"days":1,"owner_details":true})
            } else {
                json!({"from":first.to_string(),"days":days,"owner_details":true})
            };
            return (
                words(&["paired-settings", "agenda"]),
                Some(Zeroizing::new(request.to_string())),
            );
        }
        let mut args = words(&[
            "agenda",
            "--from",
            &first.to_string(),
            "--days",
            &days.to_string(),
        ]);
        if self.sample {
            args.push(if self.story { "--story" } else { "--sample" }.into());
        }
        if !self.device_keys.is_empty() {
            args.splice(0..1, words(&["mac", "compare", "--include-agenda"]));
            #[cfg(target_os = "macos")]
            if self.device.match_local {
                args.push("--match-local-blocks".into());
            }
            for id in &self.device_keys {
                args.extend(words(&["--calendar", id]));
            }
        }
        let input = cursors
            .filter(|_| !self.sample && self.device_keys.is_empty())
            .map(|c| {
                args.push("--track-changes".into());
                Zeroizing::new(json!(c).to_string())
            });
        (args, input)
    }

    pub fn has_device_selection(&self) -> bool {
        !self.device_keys.is_empty()
    }
    #[cfg(target_os = "macos")]
    pub fn receive_device_list(&mut self, value: Result<Value, String>) {
        self.nav.tools = true;
        let mut names = BTreeMap::new();
        self.device.error = match value {
            Err(message) => Some(message),
            Ok(v) => {
                for cal in view::list(&v, "calendars") {
                    if let (Some(id), Some(account), Some(name)) = (
                        cal["key"].as_str(),
                        cal["account"].as_str(),
                        cal["name"].as_str(),
                    ) {
                        names.insert(id.to_owned(), format!("{account} · {name}"));
                    }
                }
                names
                    .is_empty()
                    .then(|| "No calendars found. Check Internet Accounts on this Mac.".into())
            }
        };
        self.device.names = names;
        self.device
            .chosen
            .retain(|id| self.device.names.contains_key(id));
        if self
            .device_keys
            .iter()
            .any(|id| !self.device.names.contains_key(id))
        {
            self.device.error = Some(
                "A selected calendar is unavailable. Check the account or select another calendar."
                    .into(),
            );
            self.page = Page::default();
            self.requested.clear();
        }
    }

    #[cfg(target_os = "macos")]
    fn picker(&mut self, ui: &mut Ui, worker: &mut Worker) {
        egui::CollapsingHeader::new(if calendar_sync_providers::STORE_EDITION {"Calendars on this Mac"}else{"Calendars on this Mac · read only"}).default_open(true).show(ui, |ui| {
            muted(ui, if calendar_sync_providers::STORE_EDITION {"Choose which calendars to show. Calendar remembers your choices on this Mac. Saving an appointment requires a separate confirmation."}else{"macOS asks for full access to let this reader see events. It reads only your selection and never changes a calendar. Nothing is sent to a model."});
            if ui.add_enabled(!worker.pending.contains_key(&Job::DeviceCalendars),
                egui::Button::new(if self.device.names.is_empty() { "Choose calendars…" } else { "Refresh calendar list" })).clicked() {
                worker.start(ui.ctx(), Job::DeviceCalendars, "Reading calendar names", words(&["mac", "list"]), None);
            }
            if let Some(err) = &self.device.error {
                ui.colored_label(Color32::DARK_RED, err);
            }
            if self.device.names.is_empty() {
                return;
            }
            let mut choices: Vec<_> = self.device.names.iter().collect();
            choices.sort_by_key(|(_, name)| *name);
            egui::ScrollArea::vertical().max_height(170.).id_salt("device-list").show(ui, |ui| {
                for (id, name) in choices {
                    let mut selected = self.device.chosen.contains(id);
                    let duplicate = self.device.names.values().filter(|value| *value == name).nth(1).is_some();
                    let label = if duplicate { format!("{name} ({})", id.chars().take(8).collect::<String>()) } else { name.clone() };
                    if ui.checkbox(&mut selected, label).changed() {
                        if selected {
                            self.device.chosen.insert(id.clone());
                        } else {
                            self.device.chosen.remove(id);
                        }
                    }
                }
            });
            if !calendar_sync_providers::STORE_EDITION && worker.client.as_ref().is_ok_and(|c|c.data_dir.is_none()){
                ui.checkbox(&mut self.device.pending_match,"Group Busy blocks using local sync records");
                muted(ui,"Matches the source and destination identifiers from this Mac. Uncertain matches stay visible. No event is changed.");
            }
            if view::primary(ui, "View and compare selected calendars", !self.device.chosen.is_empty()) {
                let selection:Vec<_> = self.device.chosen.iter().cloned().collect();
                if !self.remember_device(&selection){return;}
                self.switch(false);
                self.device.match_local = self.device.pending_match;
                self.device_keys = selection;
                self.nav.tools=false;
            }
            if calendar_sync_providers::STORE_EDITION && !self.device_keys.is_empty() && ui.button("Forget this selection").clicked() && self.remember_device(&[]) {
                self.device.chosen.clear();
                self.switch(false);
            }
        });
    }

    #[cfg(target_os = "macos")]
    fn coverage(&self, ui: &mut Ui) {
        ui.group(|ui| {
            ui.strong("Availability on this Mac · read only");
            muted(ui, "Each row compares this calendar with distinct busy times on the others. Gaps may be intentional. Check calendar freshness in Apple Calendar.");
            for item in &self.page.coverage {
                let name = self.device.names.get(&item.key).map(String::as_str).unwrap_or("Calendar");
                ui.horizontal_wrapped(|ui| {
                    ui.strong(name);
                    ui.label(format!("{} busy  ·  {} covered  ·  {} partial  ·  {} missing", item.busy, item.covered, item.partial, item.missing));
                });
            }
            if self.page.linked_blocks>0{
                muted(ui,format!("{} linked blocks. Open an appointment to see each calendar’s title and time.",self.page.linked_blocks));
            }
            if self.page.missing_receipts{
                muted(ui,"Some local sync records are unavailable. Unverified blocks stay visible.");
            }
            if self.page.unconfirmed_matches > 0 {
                muted(ui, format!("{} times have different or missing event identifiers. Only confirmed links are grouped.", self.page.unconfirmed_matches));
            }
        });
    }
}

fn agenda_highlights<'a>(events: &[&'a Event], now: i64) -> (Vec<&'a Event>, Vec<&'a Event>) {
    let mut ongoing = vec![];
    let mut next = vec![];
    let mut soonest = i64::MAX;
    for &event in events {
        if event.all_day || event.standalone_copy || event.response.as_deref() == Some("declined") {
            continue;
        }
        let (Ok(start), Ok(end)) = (
            DateTime::parse_from_rfc3339(&event.start),
            DateTime::parse_from_rfc3339(&event.end),
        ) else {
            continue;
        };
        if end.timestamp() <= now {
            continue;
        }
        let start = start.timestamp();
        if start <= now {
            ongoing.push(event);
        } else if start <= soonest {
            if start < soonest {
                next.clear();
                soonest = start;
            }
            next.push(event);
        }
    }
    (ongoing, next)
}

fn needs_review(v: &Value) -> bool {
    !v.is_null() && v != false && v != ""
}

pub fn range_label(start: &str, end: &str, all_day: bool) -> String {
    view::dated_interval(&view::Slot {
        start: start.into(),
        end: end.into(),
        all_day,
        ..Default::default()
    })
}

#[derive(Clone, Copy)]
struct Span<'a> {
    event: &'a Event,
    start: u32,
    end: u32,
}

fn on_date<'a>(axis: Axis, events: &[&'a Event]) -> Vec<Span<'a>> {
    let mut spans: Vec<_> = events
        .iter()
        .filter_map(|&event| {
            let (start, end) = axis.bounds(event)?;
            Some(Span { event, start, end })
        })
        .collect();
    spans.sort_by_key(|s| (!s.event.all_day, s.start, s.end, &s.event.title));
    spans
}

/// Events sharing part of the same interval get independent, keyboard-focusable columns.
fn lanes<'a>(spans: &[Span<'a>]) -> Vec<(Span<'a>, usize, usize)> {
    let mut result = Vec::new();
    let mut first = 0;
    while first < spans.len() {
        let mut end = spans[first].end;
        let mut last = first + 1;
        while last < spans.len() && spans[last].start < end {
            end = end.max(spans[last].end);
            last += 1;
        }
        let mut lane_ends: Vec<u32> = Vec::new();
        let mut group = Vec::new();
        for &span in &spans[first..last] {
            let lane = lane_ends
                .iter()
                .position(|&v| v <= span.start)
                .unwrap_or(lane_ends.len());
            if lane == lane_ends.len() {
                lane_ends.push(span.end);
            } else {
                lane_ends[lane] = span.end;
            }
            group.push((span, lane));
        }
        result.extend(
            group
                .into_iter()
                .map(|(span, lane)| (span, lane, lane_ends.len())),
        );
        first = last;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn live_today_with_pair_but_no_individual_sign_ins() {
        let mut agenda = Agenda::default();
        let today = Local::now().date_naive();
        assert!(!agenda.sample);
        agenda.switch(true);
        assert!(agenda.sample);
        agenda.open_today(
            &json!({"accounts":[],"local_workers":[{"kind":"paired","state":"settings_pending"}]}),
        );
        assert_eq!(agenda.range(), (today, 1));
        assert!(agenda.paired && !agenda.sample);
        agenda.requested = "pair".into();
        agenda.accept(
            "pair",
            Ok(json!({"invented":true,"items":[],"from":today.to_string(),"days":1})),
        );
        assert!(agenda.error.is_some() && !agenda.sample);
        agenda.accept(
            "pair",
            Ok(json!({"invented":false,"from":today.to_string(),"days":1,"items":[]})),
        );
        assert!(agenda.loaded && agenda.error.is_none());
        agenda.accept("pair", Err("Lost connection".to_owned()));
        assert!(!agenda.sample && agenda.error.is_some());
        agenda.open_today(&json!({"accounts":[{"id":"real"}]}));
        assert!(!agenda.paired && !agenda.sample);
        assert_eq!(agenda.range(), (today, 1));
    }

    #[test]
    fn up_next_keeps_ties_and_skips_declines_and_busy_copies() {
        let mut entry = event();
        entry.all_day = false;
        entry.start = "2027-03-16T09:00:00-04:00".into();
        entry.end = "2027-03-16T09:30:00-04:00".into();
        let mut copy = entry.clone();
        copy.standalone_copy = true;
        let mut no = entry.clone();
        no.response = Some("declined".into());
        let mut other = entry.clone();
        other.id = "other".into();
        let now = DateTime::parse_from_rfc3339(&entry.start)
            .unwrap()
            .timestamp();
        let list = [&no, &entry, &copy, &other];
        assert_eq!(agenda_highlights(&list, now - 1).1.len(), 2);
        assert_eq!(agenda_highlights(&list, now).0.len(), 2);
        assert!(agenda_highlights(&list, now + 1800).0.is_empty());
    }

    fn event() -> Event {
        serde_json::from_value(json!({"id":"invented","calendar":"Example","title":"Open house","start":"2027-03-16","end":"2027-03-17","all_day":true})).unwrap()
    }

    #[test]
    fn receiving_calendar_uses_its_own_label_time_and_edit_permissions() {
        let source: Event = serde_json::from_value(json!({
            "id":"original", "endpoint":"home/source", "calendar":"Home / Appointments",
            "title":"Family appointment", "start":"2027-03-16", "end":"2027-03-17",
            "details":{"guests":[{"name":"Guest X","response":"tentative"}],"notes":"Owner note","files":[{"name":"Agenda.pdf","url":"https://example.org/file"}]},
            "all_day":true, "editable":true, "remote_id":"original", "revision":"r1",
            "open_url":"https://example.org/original",
            "copies":[
                {"id":"private","endpoint":"work/1","calendar":"Work / Shared",
                 "title":"Busy","start":"2027-03-16T14:00:00Z","end":"2027-03-16T14:45:00Z"},
                {"id":"guided","endpoint":"work/2","calendar":"Work / Shared",
                 "title":"Ask first — family commitment","start":"2027-03-16","end":"2027-03-17","all_day":true}
            ]
        })).unwrap();
        let items = [source];
        assert_eq!(calendar_view(&items, None).len(), 1);
        assert_eq!(
            calendar_view(&items, Some("home/source"))[0].copies.len(),
            0
        );
        assert!(items[0].details.is_some());
        let only = calendar_view(&items, Some("work/1"));
        assert!(only[0].details.is_none());
        assert_eq!(only.len(), 1);
        let block = &only[0];
        assert_eq!(block.title, "Busy");
        assert_eq!(block.start, "2027-03-16T14:00:00Z");
        assert!(!block.all_day && !block.editable && block.standalone_copy);
        assert!(block.copies.is_empty() && block.open_url.is_none() && block.remote_id.is_none());
        let guided = calendar_view(&items, Some("work/2"));
        assert_eq!(guided[0].id, "guided");
        assert!(guided[0].all_day);
        assert_eq!(guided[0].title, "Ask first — family commitment");
        assert!(calendar_view(&items, Some("unknown")).is_empty());
    }

    #[test]
    fn one_shared_block_on_a_destination_and_independent_invite_responses() {
        let mut first = event();
        first.endpoint = Some("personal".into());
        first.response = Some("accepted".into());
        let mut alternate = event();
        alternate.endpoint = Some("other".into());
        alternate.response = Some("tentative".into());
        first.invitations.push(alternate);
        let row=serde_json::from_value::<CopyBlock>(json!({"id":"shared","endpoint":"work","calendar":"Work","title":"Busy","start":"2027-03-16","end":"2027-03-17","all_day":true})).unwrap();
        first.copies.push(row.clone());
        let mut second = event();
        second.copies.push(row);
        let entries = [first, second];
        assert_eq!(calendar_view(&entries, Some("work")).len(), 1);
        let secondary = calendar_view(&entries, Some("other"));
        assert_eq!(secondary[0].response.as_deref(), Some("tentative"));
        assert!(secondary[0].invitations.is_empty());
        assert_eq!(calendar_view(&entries, None).len(), 2);
    }

    #[test]
    fn all_day_uses_exclusive_end_date() {
        let event = event();
        assert_eq!(
            on_date(Axis::new(example_date(), chrono_tz::UTC), &[&event]).len(),
            1
        );
        assert!(
            on_date(
                Axis::new(example_date() + Days::new(1), chrono_tz::UTC),
                &[&event]
            )
            .is_empty()
        );
    }

    #[test]
    fn overlaps_get_separate_lanes_and_adjacent_events_reuse_them() {
        let event = event();
        let spans = [(540, 630), (600, 640), (640, 720)].map(|(start, end)| Span {
            event: &event,
            start,
            end,
        });
        let layout: Vec<_> = lanes(&spans)
            .into_iter()
            .map(|(_, lane, width)| (lane, width))
            .collect();
        assert_eq!(layout, [(0, 2), (1, 2), (0, 1)]);
    }
}
