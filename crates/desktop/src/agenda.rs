use crate::client::{Job, Worker, words};
use crate::view::{self, muted};
use chrono::{DateTime, Datelike, Days, Local, NaiveDate, Timelike};
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};
use serde::Deserialize;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::BTreeMap;
use zeroize::Zeroizing;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Day,
    Week,
    Agenda,
}

#[derive(Clone, Deserialize)]
struct CopyBlock {
    id: String,
    endpoint: String,
    calendar: String,
    title: String,
    start: String,
    end: String,
    #[serde(default)]
    all_day: bool,
}

#[derive(Clone, Deserialize)]
struct Event {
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

#[derive(Default, Deserialize)]
struct Page {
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
    #[cfg(target_os = "macos")]
    #[serde(default)]
    missing_receipts: bool,
    #[serde(default)]
    errors: Vec<Value>,
}

#[cfg(target_os = "macos")]
#[derive(Deserialize)]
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
    for event in items {
        if event.endpoint.as_deref() == Some(calendar) {
            rows.push(Cow::Borrowed(event));
        }
        for copy in event.copies.iter().filter(|copy| copy.endpoint == calendar) {
            rows.push(Cow::Owned(Event {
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
    pub sample: bool,
    #[cfg(target_os = "macos")]
    device: DeviceSelection,
    device_keys: Vec<String>,
    anchor: NaiveDate,
    mode: Mode,
    requested: String,
    loaded: bool,
    pub error: Option<String>,
    page: Page,
    filter: Option<String>,
    selection: Option<(String, String)>,
    date_entry: String,
    new_title: Option<String>,
    rename_error: Option<String>,
}

fn example_date() -> NaiveDate {
    NaiveDate::from_ymd_opt(2027, 3, 16).expect("valid sample date")
}

impl Default for Agenda {
    fn default() -> Self {
        Self {
            sample: true,
            #[cfg(target_os = "macos")]
            device: DeviceSelection::default(),
            device_keys: vec![],
            anchor: example_date(),
            mode: Mode::Week,
            requested: String::new(),
            loaded: false,
            error: None,
            page: Page::default(),
            filter: None,
            selection: None,
            date_entry: String::new(),
            new_title: None,
            rename_error: None,
        }
    }
}

impl Agenda {
    pub fn refresh(&mut self) {
        self.requested.clear();
        self.selection = None;
        self.new_title = None;
    }
    pub fn switch(&mut self, sample: bool) {
        self.device_keys.clear();
        self.sample = sample;
        self.anchor = if sample {
            example_date()
        } else {
            Local::now().date_naive()
        };
        self.filter = None;
        self.requested.clear();
    }

    fn range(&self) -> (NaiveDate, u64) {
        match self.mode {
            Mode::Day => (self.anchor, 1),
            Mode::Week => (
                self.anchor - Days::new(self.anchor.weekday().num_days_from_monday().into()),
                7,
            ),
            Mode::Agenda => (self.anchor, 7),
        }
    }

    pub fn accept(&mut self, request: &str, value: Result<Value, String>) {
        if request != self.requested {
            return;
        }
        self.loaded = true;
        match value.and_then(|v| {
            serde_json::from_value(v)
                .map_err(|_| "This command returned an unreadable owner calendar.".into())
        }) {
            Ok(page) => self.page = page,
            Err(message) => self.error = Some(message),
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
                self.requested.clear();
            }
            Err(message) => self.rename_error = Some(message),
        }
    }

    fn load(&mut self, ctx: &egui::Context, worker: &mut Worker) {
        let (first, days) = self.range();
        let mut key = format!("{}-{first}-{days}", self.sample);
        if !self.device_keys.is_empty() {
            key.push_str(&self.device_keys.join(","));
            #[cfg(target_os = "macos")]
            if self.device.match_local {
                key.push_str("-linked");
            }
        }
        if self.requested == key {
            return;
        }
        self.loaded = false;
        self.error = None;
        self.page = Page::default();
        self.selection = None;
        self.new_title = None;
        self.rename_error = None;
        self.requested.clone_from(&key);
        let mut args = words(&[
            "agenda",
            "--from",
            &first.to_string(),
            "--days",
            &days.to_string(),
        ]);
        if self.sample {
            args.push("--sample".into());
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
        worker.start(ctx, Job::Agenda(key), "Reading calendar events", args, None);
    }

    #[cfg(target_os = "macos")]
    pub fn receive_device_list(&mut self, value: Result<Value, String>) {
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
            self.switch(true);
        }
    }

    #[cfg(target_os = "macos")]
    fn picker(&mut self, ui: &mut Ui, worker: &mut Worker) {
        ui.collapsing("Calendars on this Mac · read only", |ui| {
            muted(ui, "macOS asks for full access to let this reader see events. It reads only your selection and never changes a calendar. Nothing is sent to a model.");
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
            if worker.client.as_ref().is_ok_and(|c|c.data_dir.is_none()){
                ui.checkbox(&mut self.device.pending_match,"Group Busy blocks using local sync records");
                muted(ui,"Matches the source and destination identifiers from this Mac. Uncertain matches stay visible. No event is changed.");
            }
            if view::primary(ui, "View and compare selected calendars", !self.device.chosen.is_empty()) {
                self.switch(false);
                self.device.match_local = self.device.pending_match;
                self.device_keys = self.device.chosen.iter().cloned().collect();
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

    pub fn ui(&mut self, ui: &mut Ui, worker: &mut Worker, connected: bool) {
        #[cfg(target_os = "macos")]
        self.picker(ui, worker);
        ui.horizontal_wrapped(|ui| {
            ui.heading(
                RichText::new(self.anchor.format("%B %Y").to_string())
                    .size(32.)
                    .strong(),
            );
            if self.sample {
                muted(ui, "Invented calendars");
            }
        });
        ui.horizontal_wrapped(|ui| {
            let distance = Days::new(if self.mode == Mode::Day { 1 } else { 7 });
            if ui.button("Previous").clicked()
                && let Some(day) = self.anchor.checked_sub_days(distance)
            {
                self.anchor = day;
            }
            if ui
                .button(if self.sample { "Sample date" } else { "Today" })
                .clicked()
            {
                self.anchor = if self.sample {
                    example_date()
                } else {
                    Local::now().date_naive()
                };
            }
            if ui.button("Next").clicked()
                && let Some(day) = self.anchor.checked_add_days(distance)
            {
                self.anchor = day;
            }
            ui.separator();
            for (mode, label) in [
                (Mode::Day, "Day"),
                (Mode::Week, "Week"),
                (Mode::Agenda, "Agenda"),
            ] {
                ui.selectable_value(&mut self.mode, mode, label);
            }
            ui.menu_button("Go to date", |ui| {
                let label = ui.label("Date (YYYY-MM-DD)").id;
                let response = ui
                    .text_edit_singleline(&mut self.date_entry)
                    .labelled_by(label);
                let date = NaiveDate::parse_from_str(self.date_entry.trim(), "%Y-%m-%d")
                    .ok()
                    .filter(|v| (1900..=2200).contains(&v.year()));
                if (ui
                    .add_enabled(date.is_some(), egui::Button::new("Go"))
                    .clicked()
                    || (response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))))
                    && let Some(date) = date
                {
                    self.anchor = date;
                    ui.close();
                }
            });
            if ui.button("Refresh").clicked() {
                self.requested.clear();
            }
        });
        self.load(ui.ctx(), worker);
        if let Some(message) = &self.error {
            ui.colored_label(Color32::DARK_RED, message);
        }
        for error in &self.page.errors {
            let message = error
                .as_str()
                .or_else(|| error["error"].as_str())
                .or_else(|| error["message"].as_str())
                .unwrap_or("A connected calendar could not be read.");
            let calendar = error["calendar"].as_str().unwrap_or_default();
            ui.colored_label(
                Color32::from_rgb(127, 68, 29),
                format!("{calendar} {message}").trim(),
            );
        }
        let calendars: BTreeMap<_, _> =
            self.page
                .items
                .iter()
                .flat_map(|event| {
                    event
                        .endpoint
                        .iter()
                        .map(|id| (id.clone(), view::calendar_name(&event.calendar)))
                        .chain(event.copies.iter().map(|copy| {
                            (copy.endpoint.clone(), view::calendar_name(&copy.calendar))
                        }))
                })
                .collect();
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_label("Calendar filter")
                .selected_text(
                    self.filter
                        .as_ref()
                        .and_then(|id| calendars.get(id).cloned())
                        .unwrap_or_else(|| "All calendars".into()),
                )
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.filter, None, "All calendars");
                    for (id, label) in &calendars {
                        let duplicate = calendars
                            .values()
                            .filter(|name| *name == label)
                            .nth(1)
                            .is_some();
                        ui.selectable_value(
                            &mut self.filter,
                            Some(id.clone()),
                            if duplicate {
                                format!("{label} ({id})")
                            } else {
                                label.clone()
                            },
                        );
                    }
                });
            muted(ui, "Local time");
            if (connected || !self.device_keys.is_empty())
                && ui
                    .button(if self.sample {
                        "Open connected calendars"
                    } else {
                        "Open invented calendars"
                    })
                    .clicked()
            {
                self.switch(!self.sample);
                ui.ctx().request_repaint();
            }
        });
        if !self.loaded || self.error.is_some() {
            return;
        }
        #[cfg(target_os = "macos")]
        if !self.device_keys.is_empty() {
            self.coverage(ui);
        }
        let rows = calendar_view(&self.page.items, self.filter.as_deref());
        let visible: Vec<_> = rows.iter().map(Cow::as_ref).collect();
        let (first, count) = self.range();
        let dates: Vec<_> = (0..count).map(|n| first + Days::new(n)).collect();
        ui.add_space(6.);
        match self.mode {
            Mode::Agenda => {
                if visible.is_empty() {
                    muted(ui, "No events in these seven days.");
                }
                for day in &dates {
                    let here = on_date(*day, &visible);
                    if here.is_empty() {
                        continue;
                    }
                    ui.strong(day.format("%A, %B %-d").to_string());
                    for span in here {
                        let event = span.event;
                        ui.horizontal_wrapped(|ui| {
                            ui.label(if event.all_day {
                                "All day".to_owned()
                            } else {
                                format!("{}–{}", time(span.start), time(span.end))
                            });
                            if ui.button(&event.title).clicked() {
                                self.selection = Some((event.calendar.clone(), event.id.clone()));
                            }
                            muted(ui, view::calendar_name(&event.calendar));
                            if event.standalone_copy {
                                muted(
                                    ui,
                                    if self.device_keys.is_empty() {
                                        "Synced block"
                                    } else {
                                        "Calendar copy"
                                    },
                                );
                            } else if !event.copies.is_empty() {
                                ui.label(format!(
                                    "{} {}",
                                    event.copies.len(),
                                    if self.device_keys.is_empty() {
                                        "synced"
                                    } else {
                                        "other calendars"
                                    }
                                ));
                            }
                        });
                    }
                    ui.separator();
                }
            }
            _ => {
                if let Some(key) = timetable(ui, &dates, &visible, self.anchor) {
                    self.selection = Some(key);
                }
            }
        }
        if let Some(key) = &self.selection
            && let Some(event) = visible
                .into_iter()
                .find(|e| e.calendar == key.0 && e.id == key.1)
        {
            let modal = egui::Modal::new(egui::Id::new("owner-event-details")).show(ui.ctx(), |ui| {
                ui.set_max_width(480.);
                ui.heading(&event.title);
                muted(ui, view::calendar_name(&event.calendar));
                ui.label(range_label(&event.start, &event.end, event.all_day));
                if event.standalone_copy {
                    muted(ui, if self.device_keys.is_empty() { "Synced availability. The original is outside the calendars shown here." } else { "This calendar’s own entry. Switch to all calendars to inspect related events." });
                } else if !event.copies.is_empty() {
                    let label = if self.device_keys.is_empty() { "Synced copies" } else { "Copies on other calendars" };
                    ui.collapsing(format!("{label} ({})", event.copies.len()), |ui| {
                        for copy in &event.copies {
                            ui.strong(&copy.title);
                            ui.label(view::calendar_name(&copy.calendar));
                            muted(ui, range_label(&copy.start, &copy.end, copy.all_day || event.all_day));
                        }
                    });
                }
                if !event.standalone_copy && let Some(url) = event.open_url.as_ref().filter(|s| s.starts_with("https://")) {
                    ui.hyperlink_to("Open original in provider calendar", url);
                }
                if !self.sample && !event.standalone_copy && event.editable
                    && let (Some(endpoint), Some(remote_id), Some(revision)) = (event.endpoint.as_deref(), event.remote_id.as_deref(), event.revision.as_deref())
                    && !endpoint.is_empty() && !remote_id.is_empty() && !revision.is_empty() {
                    if let Some(value) = &mut self.new_title {
                        let label = ui.label("Original event title").id;
                        ui.text_edit_singleline(value).labelled_by(label);
                        if let Some(error) = &self.rename_error { ui.colored_label(Color32::DARK_RED, error); }
                        let ready = !value.trim().is_empty() && value.trim() != event.title && !worker.pending.contains_key(&Job::Rename);
                        if view::primary(ui, "Save title on original calendar", ready) {
                            let args = words(&["edit-title", "--calendar", endpoint, "--event", remote_id, "--revision", revision, "--confirm"]);
                            worker.start(ui.ctx(), Job::Rename, "Updating original event", args, Some(Zeroizing::new(value.trim().to_string())));
                        }
                    } else if ui.button("Rename original event").clicked() {
                        self.new_title = Some(event.title.clone());
                    }
                }
                if ui.button("Close").clicked() { ui.close(); }
            });
            if modal.should_close() {
                self.selection = None;
                self.new_title = None;
                self.rename_error = None;
            }
        }
    }
}

fn local(text: &str) -> Option<(NaiveDate, u32)> {
    let value = DateTime::parse_from_rfc3339(text)
        .ok()?
        .with_timezone(&Local);
    Some((value.date_naive(), value.hour() * 60 + value.minute()))
}

fn time(minute: u32) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

fn range_label(start: &str, end: &str, all_day: bool) -> String {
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

fn on_date<'a>(day: NaiveDate, events: &[&'a Event]) -> Vec<Span<'a>> {
    let mut spans = Vec::new();
    for &event in events {
        let bounds = if event.all_day {
            let a = NaiveDate::parse_from_str(&event.start, "%Y-%m-%d").ok();
            let b = NaiveDate::parse_from_str(&event.end, "%Y-%m-%d").ok();
            a.zip(b).map(|(a, b)| ((a, 0), (b, 0)))
        } else {
            local(&event.start).zip(local(&event.end))
        };
        let Some(((start_date, start), (end_date, end))) = bounds else {
            continue;
        };
        if day < start_date || day > end_date || (day == end_date && end == 0) {
            continue;
        }
        let start = if day == start_date { start } else { 0 };
        let end = if day == end_date { end } else { 1440 };
        if end > start {
            spans.push(Span { event, start, end });
        }
    }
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

fn timetable(
    ui: &mut Ui,
    dates: &[NaiveDate],
    events: &[&Event],
    anchor: NaiveDate,
) -> Option<(String, String)> {
    let daily: Vec<_> = dates.iter().map(|&day| on_date(day, events)).collect();
    let timed = daily.iter().flatten().filter(|s| !s.event.all_day);
    let first_hour = timed
        .clone()
        .map(|s| s.start / 60)
        .min()
        .unwrap_or(8)
        .min(8);
    let last_hour = timed
        .map(|s| s.end.div_ceil(60))
        .max()
        .unwrap_or(18)
        .max(18);
    let all_rows = daily
        .iter()
        .map(|day| day.iter().filter(|s| s.event.all_day).count())
        .max()
        .unwrap_or(0);
    let mut selected = None;
    egui::ScrollArea::horizontal()
        .id_salt("calendar-time-grid")
        .show(ui, |ui| {
            let width = ui
                .available_width()
                .max(if dates.len() == 1 { 320. } else { 690. });
            let header = 43. + all_rows as f32 * 27.;
            let scale = 55.;
            let height = header + (last_hour - first_hour) as f32 * scale + 18.;
            let (bounds, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
            let origin = bounds.min;
            let painter = ui.painter_at(bounds);
            painter.rect_filled(bounds, 5., Color32::WHITE);
            let gutter = 46.;
            let column = (width - gutter) / dates.len() as f32;
            let grid_top = origin.y + header;
            if all_rows > 0 {
                painter.text(
                    Pos2::new(origin.x + 3., origin.y + 48.),
                    Align2::LEFT_TOP,
                    "All day",
                    FontId::proportional(11.),
                    view::MUTED,
                );
            }
            for hour in first_hour..=last_hour {
                let y = grid_top + (hour - first_hour) as f32 * scale;
                painter.line_segment(
                    [
                        Pos2::new(origin.x + gutter, y),
                        Pos2::new(bounds.right(), y),
                    ],
                    Stroke::new(1_f32, view::EDGE),
                );
                painter.text(
                    Pos2::new(origin.x + 3., y + 1.),
                    Align2::LEFT_TOP,
                    format!("{hour:02}:00"),
                    FontId::proportional(11.),
                    view::MUTED,
                );
            }
            for (i, (day, spans)) in dates.iter().zip(&daily).enumerate() {
                let x = origin.x + gutter + i as f32 * column;
                painter.line_segment(
                    [Pos2::new(x, origin.y), Pos2::new(x, bounds.bottom())],
                    Stroke::new(1_f32, view::EDGE),
                );
                let header_rect =
                    Rect::from_min_size(Pos2::new(x + 1., origin.y), Vec2::new(column - 1., 40.));
                painter.rect_filled(
                    header_rect,
                    0.,
                    if *day == anchor {
                        view::WASH
                    } else {
                        Color32::WHITE
                    },
                );
                painter.text(
                    header_rect.center(),
                    Align2::CENTER_CENTER,
                    day.format("%a %-d"),
                    FontId::proportional(16.),
                    view::PINE,
                );
                let mut draw = |event: &Event, rect: Rect, label: String| {
                    let id = ui.make_persistent_id((day, &event.calendar, &event.id));
                    let hit = ui.interact(rect, id, Sense::click());
                    let accessible = format!(
                        "{}{} · {} · {}",
                        if event.standalone_copy {
                            "Synced block · "
                        } else {
                            ""
                        },
                        event.title,
                        view::calendar_name(&event.calendar),
                        range_label(&event.start, &event.end, event.all_day)
                    );
                    hit.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &accessible)
                    });
                    if hit.clicked() {
                        selected = Some((event.calendar.clone(), event.id.clone()));
                    }
                    let colors = if event.standalone_copy {
                        (
                            Color32::from_rgb(242, 244, 244),
                            Color32::from_rgb(79, 94, 92),
                        )
                    } else {
                        event_colors(&event.calendar)
                    };
                    painter.rect_filled(rect, 4., colors.0);
                    painter.rect_filled(
                        Rect::from_min_size(rect.min, Vec2::new(3., rect.height())),
                        1.,
                        colors.1,
                    );
                    if hit.hovered() || hit.has_focus() {
                        painter.rect_stroke(
                            rect,
                            4.,
                            Stroke::new(2_f32, view::PINE),
                            egui::StrokeKind::Inside,
                        );
                    }
                    let clipped = painter.with_clip_rect(rect.shrink(2.).intersect(ui.clip_rect()));
                    let mut job = egui::text::LayoutJob::simple(
                        label,
                        FontId::proportional(12.),
                        view::INK,
                        (rect.width() - 10.).max(1.),
                    );
                    job.wrap.max_rows = ((rect.height() - 3.) / 14.5).floor().max(1.) as usize;
                    let text = clipped.layout_job(job);
                    clipped.galley(rect.min + Vec2::new(6., 2.), text, view::INK);
                    hit.on_hover_text(accessible);
                };
                for (n, span) in spans.iter().filter(|s| s.event.all_day).enumerate() {
                    let rect = Rect::from_min_size(
                        Pos2::new(x + 2., origin.y + 41. + n as f32 * 27.),
                        Vec2::new(column - 4., 24.),
                    );
                    draw(span.event, rect, span.event.title.clone());
                }
                let timed: Vec<_> = spans.iter().copied().filter(|s| !s.event.all_day).collect();
                for (span, lane, total) in lanes(&timed) {
                    let lane_width = column / total as f32;
                    let top = grid_top + (span.start as f32 / 60. - first_hour as f32) * scale;
                    let height = (span.end - span.start) as f32 / 60. * scale;
                    let rect = Rect::from_min_size(
                        Pos2::new(x + lane as f32 * lane_width + 1., top + 1.),
                        Vec2::new((lane_width - 2.).max(1.), (height - 2.).max(4.)),
                    );
                    let label = if rect.height() < 32. || rect.width() < 75. {
                        span.event.title.clone()
                    } else {
                        format!("{} {}", time(span.start), span.event.title)
                    };
                    draw(span.event, rect, label);
                }
            }
        });
    selected
}

fn event_colors(calendar: &str) -> (Color32, Color32) {
    let palette = [
        (
            Color32::from_rgb(225, 240, 232),
            Color32::from_rgb(51, 108, 80),
        ),
        (
            Color32::from_rgb(226, 237, 249),
            Color32::from_rgb(61, 94, 143),
        ),
        (
            Color32::from_rgb(248, 236, 217),
            Color32::from_rgb(145, 92, 35),
        ),
        (
            Color32::from_rgb(239, 231, 247),
            Color32::from_rgb(116, 82, 146),
        ),
    ];
    palette[calendar.bytes().fold(0usize, |v, b| {
        v.wrapping_mul(31).wrapping_add(usize::from(b))
    }) % palette.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event() -> Event {
        serde_json::from_value(json!({"id":"invented","calendar":"Example","title":"Open house","start":"2027-03-16","end":"2027-03-17","all_day":true})).unwrap()
    }

    #[test]
    fn receiving_calendar_uses_its_own_label_time_and_edit_permissions() {
        let source: Event = serde_json::from_value(json!({
            "id":"original", "endpoint":"home/source", "calendar":"Home / Appointments",
            "title":"Family appointment", "start":"2027-03-16", "end":"2027-03-17",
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
            2
        );
        let only = calendar_view(&items, Some("work/1"));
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
    fn all_day_uses_exclusive_end_date() {
        let event = event();
        assert_eq!(on_date(example_date(), &[&event]).len(), 1);
        assert!(on_date(example_date() + Days::new(1), &[&event]).is_empty());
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
