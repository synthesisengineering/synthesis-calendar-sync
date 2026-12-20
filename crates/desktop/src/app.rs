use crate::agenda::Agenda;
use crate::client::{Capture, Job, Options, Reply, StartView, Worker, words};
use crate::migration::{Devices, Migration};
use crate::retirement::Retirement;
use crate::view::{self, Slot, card, field, input, list, muted, primary, title};
use eframe::egui::{self, Color32, Context, Frame, Margin, RichText, Ui};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Calendar,
    Schedule,
    Accounts,
    Routes,
    Migration,
    Devices,
    Health,
}

#[derive(Default)]
struct RouteForm {
    from: String,
    from_calendar: String,
    to: String,
    to_calendar: String,
    rules: RulesForm,
}

#[derive(Default)]
struct RulesForm {
    guidance: bool,
    reason_readers: String,
    guidance_readers: String,
    allow_focus: bool,
}

impl RulesForm {
    fn from_route(route: &Value) -> Self {
        let rules = &route["rules"];
        let readers = |field: &str| {
            list(rules, field)
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        };
        Self {
            guidance: rules["guidance"].as_bool().unwrap_or(false),
            reason_readers: readers("reason_readers"),
            guidance_readers: readers("guidance_readers"),
            allow_focus: rules["book_over_focus"].as_bool().unwrap_or(false),
        }
    }

    fn controls(&mut self, ui: &mut Ui) {
        ui.strong("What may a title say?");
        ui.radio_value(&mut self.guidance, false, "Busy only");
        ui.radio_value(
            &mut self.guidance,
            true,
            "Scheduling guidance for approved readers",
        );
        if self.guidance {
            muted(
                ui,
                "Enter the provider identities of everyone permitted to read titles, separated by commas. Synthesis Calendar checks the destination’s actual readers before sharing either detail.",
            );
            input(
                ui,
                "Who may see the reason?",
                &mut self.reason_readers,
                "Reader identities",
                false,
            );
            input(
                ui,
                "Who may see booking guidance?",
                &mut self.guidance_readers,
                "Reader identities",
                false,
            );
            ui.checkbox(
                &mut self.allow_focus,
                "Allow those readers to book over focus time",
            );
        }
    }

    fn args(&self) -> Vec<String> {
        let mut args = words(&["--policy", if self.guidance { "guidance" } else { "busy" }]);
        if self.guidance {
            for (flag, readers) in [
                ("--reason-reader", &self.reason_readers),
                ("--guidance-reader", &self.guidance_readers),
            ] {
                for reader in readers.split(',').map(str::trim).filter(|r| !r.is_empty()) {
                    args.extend(words(&[flag, reader]));
                }
            }
            if self.allow_focus {
                args.push("--book-over-focus".into());
            }
        }
        args
    }
}

#[derive(Default)]
struct Preview {
    route: String,
    approval: String,
    rows: Vec<Slot>,
    notices: Vec<String>,
    audience: Value,
    existing: Vec<Value>,
}

enum Confirmation {
    Enable(String),
    Remove(String),
    Disconnect(String),
}

pub type Outcome = Arc<Mutex<Option<Result<(), String>>>>;

pub struct Desktop {
    worker: Worker,
    selected: Tab,
    agenda: Agenda,
    migration: Migration,
    devices: Devices,
    initial_status: bool,
    demo: Vec<Slot>,
    demo_finished: bool,
    demo_scenario: String,
    google: crate::google_demo::GoogleDemo,
    isolated_demo: bool,
    details: bool,
    status: Value,
    paired_editor: crate::paired_settings::Editor,
    last_refresh: Instant,
    reports: crate::health::Reading,
    model: Value,
    service: Value,
    calendars: BTreeMap<String, Value>,
    setup: crate::standalone::Setup,
    reader_consent: Option<String>,
    route: RouteForm,
    mesh_mode: bool,
    mesh_calendars: BTreeSet<String>,
    edit_policy: Option<(String, RulesForm)>,
    preview: Option<Preview>,
    retirement: Retirement,
    startup_retirement: Option<String>,
    target: String,
    notice: Option<(bool, String)>,
    live_action: Option<Confirmation>,
    edit_ref: String,
    edit_category: String,
    capture: Option<Capture>,
    unattended: bool,
    started: Instant,
    paint_frames: usize,
    capture_sent: bool,
    outcome: Outcome,
}

impl Desktop {
    pub fn new(ctx: &Context, options: Options, outcome: Outcome) -> Self {
        view::style(ctx);
        let mut worker = Worker::new(options.data_dir);
        let isolated_demo = matches!(options.view, StartView::GoogleDemo);
        if isolated_demo || matches!(options.view, StartView::Assistant) {
            worker.start(
                ctx,
                Job::Demo,
                "Opening examples",
                if isolated_demo {
                    options.google.args()
                } else {
                    words(&["demo"])
                },
                None,
            );
        }
        // Automated screenshots and smoke tests must never open a personal agenda.
        let sample_capture = options.smoke_test || options.screenshot.is_some();
        let layout = match options.screenshot {
            Some(Capture::Sample(mode)) => Some(mode),
            _ if sample_capture => Some(crate::agenda::Mode::Day),
            _ => None,
        };
        let agenda = Agenda::initial(layout);
        if !sample_capture && !isolated_demo {
            agenda.display_options(ctx);
        }
        if !isolated_demo {
            worker.start(
                ctx,
                Job::Status,
                "Reading local settings",
                words(&["status"]),
                None,
            );
        }
        if matches!(options.view, StartView::Health) {
            worker.start(
                ctx,
                Job::Model,
                "Checking local model",
                words(&["model", "status"]),
                None,
            );
            worker.start(
                ctx,
                Job::Service,
                "Checking background startup",
                words(&["service", "status"]),
                None,
            );
        }
        Self {
            worker,
            selected: match options.view {
                StartView::Calendar => Tab::Calendar,
                StartView::Assistant | StartView::GoogleDemo => Tab::Schedule,
                StartView::Migration | StartView::Coverage | StartView::CoverageExample => {
                    Tab::Migration
                }
                StartView::Devices => Tab::Devices,
                StartView::Routes => Tab::Routes,
                StartView::Health => Tab::Health,
            },
            agenda,
            migration: Migration::new(options.view),
            devices: Devices::default(),
            initial_status: !sample_capture,
            demo: Vec::new(),
            demo_finished: false,
            demo_scenario: "normal".into(),
            google: options.google,
            isolated_demo,
            details: false,
            status: Value::Null,
            paired_editor: Default::default(),
            last_refresh: Instant::now(),
            reports: Default::default(),
            model: Value::Null,
            service: Value::Null,
            calendars: BTreeMap::new(),
            setup: Default::default(),
            reader_consent: None,
            route: RouteForm::default(),
            mesh_mode: true,
            mesh_calendars: BTreeSet::new(),
            edit_policy: None,
            preview: None,
            retirement: Retirement::default(),
            startup_retirement: options.retirement_route,
            target: String::new(),
            notice: None,
            live_action: None,
            edit_ref: String::new(),
            edit_category: String::new(),
            capture: options.screenshot,
            unattended: options.smoke_test,
            started: Instant::now(),
            paint_frames: 0,
            capture_sent: false,
            outcome,
        }
    }

    fn start(&mut self, ctx: &Context, job: Job, label: &str, args: &[&str]) {
        self.worker.start(ctx, job, label, words(args), None);
    }

    fn refresh(&mut self, ctx: &Context) {
        self.last_refresh = Instant::now();
        self.start(ctx, Job::Status, "Reading local settings", &["status"]);
    }

    fn apply_reply(&mut self, ctx: &Context, reply: Reply) {
        if let Job::RetirementPreview(generation) = reply.job {
            self.retirement.accept(generation, reply.value);
            return;
        }
        if let Job::Projection(key) = &reply.job {
            self.agenda.projection.accept(key, reply.value);
            return;
        }
        if let Job::PairedReview(action) = &reply.job {
            self.agenda.review_response(action, &reply.value);
            if action == "sync-read" {
                self.paired_editor.review.refresh_evidence(reply.value);
                return;
            }
            if self.paired_editor.review.accept(action, reply.value) {
                self.agenda.refresh();
                self.refresh(ctx);
            }
            return;
        }
        if matches!(reply.job, Job::PairedSettings) {
            self.paired_editor.accept(reply.value);
            return;
        }
        if matches!(reply.job, Job::DeviceStatus) {
            self.devices.accept(reply.value);
            return;
        }
        if matches!(reply.job, Job::DeviceProfile) {
            self.devices.accept_profile(reply.value);
            return;
        }
        if matches!(reply.job, Job::DevicePairCode) {
            self.devices.accept_pair_code(reply.value);
            return;
        }
        if let Job::MigrationReview(generation) = reply.job {
            self.migration.accept(generation, reply.value);
            return;
        }
        if let Job::MigrationCoverage(generation) = reply.job {
            self.migration.accept_coverage(generation, reply.value);
            return;
        }
        if let Job::MigrationChange(generation) = reply.job {
            if reply.value.is_ok() {
                self.agenda.refresh();
                self.refresh(ctx);
            }
            if self.migration.is_current(generation) {
                match reply.value {
                    Ok(_) => {
                        self.migration.load(ctx, &mut self.worker);
                        self.notice = Some((false, "Local review updated.".into()));
                    }
                    Err(error) => self.notice = Some((true, error)),
                }
            }
            return;
        }
        #[cfg(target_os = "macos")]
        if let Job::DeviceCalendars = &reply.job {
            self.agenda.receive_device_list(reply.value);
            return;
        }
        if let Job::Reminders(request) = &reply.job {
            self.agenda
                .reminder_reply(*request, reply.value, chrono::Utc::now());
            return;
        }
        if let Job::Agenda(request) = &reply.job {
            self.agenda.accept(request, reply.value);
            return;
        }
        if matches!(&reply.job, Job::OwnerEvent) {
            self.agenda.owner_result(reply.value);
            return;
        }
        if let Job::Rename = &reply.job {
            self.agenda.renamed(reply.value);
            return;
        }
        if matches!(reply.job, Job::Demo) {
            self.demo_finished = true;
        }
        let result = if reply.job == Job::Status {
            self.reports
                .receive(reply.value, chrono::Utc::now().timestamp())
        } else {
            reply.value
        };
        let value = match result {
            Ok(v) => v,
            Err(err) => {
                if reply.job == Job::Model {
                    self.model = Value::Null;
                }
                if reply.job == Job::Service {
                    self.service = Value::Null;
                }
                if matches!(reply.job, Job::ModelTransfer) {
                    self.setup.pause_download();
                }
                if matches!(reply.job, Job::Status) {
                    if self.initial_status {
                        self.status = Value::Null;
                    }
                    if self.startup_retirement.take().is_some() {
                        self.retirement.failed(err.clone());
                    }
                    // The persistent health message follows the next good read.
                    // Do not leave a second, transient error over the refreshed day.
                    if !self.initial_status {
                        return;
                    }
                }
                self.notice = Some((true, err));
                return;
            }
        };
        let mut message = None;
        match reply.job {
            Job::Demo => match self.google.parse(&value) {
                Ok(rows) => self.demo = rows,
                Err(err) => self.notice = Some((true, err)),
            },
            Job::Status => {
                if let Some(route) = self.startup_retirement.take() {
                    self.retirement.open_configured(
                        ctx,
                        &route,
                        list(&value, "routes"),
                        &mut self.worker,
                    );
                    if let Err(error) = self.retirement.checked() {
                        self.notice = Some((true, error));
                    }
                }
                if self.initial_status && !self.agenda.sample {
                    self.agenda.open_today(&value);
                    #[cfg(all(target_os = "macos", feature = "mac-app-store"))]
                    if !self.unattended
                        && self
                            .worker
                            .client
                            .as_ref()
                            .is_ok_and(|c| c.data_dir.is_none())
                    {
                        self.agenda.restore_store_selection();
                    }
                }
                self.initial_status = false;
                self.status = value;
            }
            #[cfg(target_os = "macos")]
            Job::DeviceCalendars => unreachable!(),
            Job::Agenda(_)
            | Job::Reminders(_)
            | Job::OwnerEvent
            | Job::Rename
            | Job::MigrationReview(_)
            | Job::MigrationChange(_)
            | Job::RetirementPreview(_)
            | Job::MigrationCoverage(_) => unreachable!(),
            Job::MigrationMode => {
                self.status["migration"] = value;
                self.agenda.refresh();
                self.refresh(ctx);
            }
            Job::Projection(_)
            | Job::PairedReview(_)
            | Job::PairedSettings
            | Job::DeviceStatus
            | Job::DeviceProfile
            | Job::DevicePairCode => {
                unreachable!()
            }
            job @ (Job::DeviceChange | Job::DeviceGoogleSignIn) => {
                self.devices.refresh_after_change();
                self.start(
                    ctx,
                    Job::DeviceStatus,
                    "Checking sync responsibility",
                    &["coordination", "status"],
                );
                self.start(
                    ctx,
                    Job::DeviceProfile,
                    "Checking the saved device connection",
                    &["coordination", "profile"],
                );
                self.refresh(ctx);
                message = Some(if job == Job::DeviceGoogleSignIn {
                    "Google sign-in for device coordination completed.".into()
                } else {
                    "Device choice recorded.".into()
                });
            }
            Job::ModelTransfer => {
                self.setup
                    .received(ctx, &mut self.worker, &mut self.model, value);
            }
            Job::Model => self.model = value,
            Job::SetupModel => {
                self.model = value;
                message = Some("Local model settings updated.".into());
            }
            Job::Service => self.service = value,
            Job::Connect => {
                self.setup.connected(&value);
                message = Some(format!(
                    "Connected {} · review your visible calendars in Accounts.",
                    field(&value, "identity")
                ));
                self.selected = Tab::Calendar;
                self.agenda.switch(false);
                self.initial_status = true;
                self.refresh(ctx);
            }
            Job::AuthorizeReaders(_) => {
                self.reader_consent = None;
                message = Some("Microsoft account consent updated. Preview the destination again to check its readers.".into());
                self.refresh(ctx);
            }
            Job::AuthorizeWrites(_) => {
                message=Some("Calendar write access was authorized for this account. Review the intended route before enabling it.".into());
                self.refresh(ctx);
            }
            Job::Remove(_) | Job::Disconnect(_) => {
                self.preview = None;
                self.retirement.clear();
                self.mesh_calendars.clear();
                self.agenda.projection = Default::default();
                self.agenda.refresh();
                message = Some(
                    if value["modified_agenda"] == true {
                        "Access revoked. The manually edited export file was left untouched."
                    } else {
                        "Removed. Local settings have been refreshed."
                    }
                    .into(),
                );
                self.refresh(ctx);
            }
            Job::SetPolicy(route) | Job::EditEvent(route) => {
                self.preview = None;
                self.edit_policy = None;
                self.edit_ref.clear();
                self.edit_category.clear();
                self.start(
                    ctx,
                    Job::Preview(route.clone()),
                    "Updating preview after your correction",
                    &["preview", &route],
                );
                self.refresh(ctx);
            }
            Job::Calendars(account) => {
                self.calendars.insert(account, value);
            }
            Job::AddRoute => {
                self.preview = None;
                message =
                    Some("Route saved. Preview its proposed changes before enabling it.".into());
                self.refresh(ctx);
            }
            Job::Mesh => {
                self.preview = None;
                self.mesh_calendars.clear();
                message = Some(format!(
                    "Created {} paused routes. {} directions already existed. Preview each direction before enabling it.",
                    value["created"], value["existing"]
                ));
                self.refresh(ctx);
            }
            Job::Preview(id) => match view::slots(&value) {
                Ok(rows) => {
                    let approval = field(&value, "approval").to_owned();
                    self.preview = Some(Preview {
                        route: id,
                        approval,
                        rows,
                        audience: value["audience"].clone(),
                        existing: list(&value, "possible_existing_blocks").to_owned(),
                        notices: value
                            .get("warnings")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .map(String::from)
                            .collect(),
                    });
                    self.target.clear();
                    self.edit_ref.clear();
                    self.edit_category.clear();
                }
                Err(err) => self.notice = Some((true, err)),
            },
            Job::Enable(_) => {
                self.preview = None;
                message = Some("Route enabled for the previewed policy.".into());
                self.refresh(ctx);
            }
            Job::Pause(_) => {
                self.preview = None;
                message = Some("Route paused.".into());
                self.refresh(ctx);
            }
            Job::Sync(_) => {
                self.preview = None;
                self.retirement.clear();
                if let Some(error) = list(&value, "errors").first() {
                    self.notice = Some((
                        true,
                        format!("Sync needs attention. {}", field(error, "error")),
                    ));
                } else {
                    message = Some(
                        "Sync pass finished. The current route status is available below.".into(),
                    );
                }
                self.refresh(ctx);
            }
            Job::SetService(installed) => {
                message = Some(
                    if installed {
                        if value["requires_approval"]==true {"Allow Calendar in System Settings → General → Login Items to finish setup."} else {"Background startup enabled."}
                    } else {
                        "Background startup removed."
                    }
                    .into(),
                );
                self.start(
                    ctx,
                    Job::Service,
                    "Reading background status",
                    &["service", "status"],
                );
                self.refresh(ctx);
            }
        }
        if let Some(message) = message {
            self.notice = Some((false, message));
        }
    }

    fn header(&mut self, ctx: &Context) {
        let mut target = None;
        egui::TopBottomPanel::top("header")
            .frame(
                Frame::new()
                    .fill(Color32::WHITE)
                    .inner_margin(Margin::symmetric(20, 11)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let compact = ui.available_width() < 850.;
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(30., 30.), egui::Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(rect, 8., view::PINE);
                    for k in [0., 1., 2.] {
                        let y = rect.top() + 8. + k * 6.;
                        p.line_segment(
                            [
                                egui::pos2(rect.left() + 7. + k * 2., y),
                                egui::pos2(rect.right() - 7. - (2. - k) * 2., y),
                            ],
                            egui::Stroke::new(2.6_f32, Color32::WHITE),
                        );
                    }
                    ui.label(
                        RichText::new(if compact {
                            "Synthesis"
                        } else {
                            "Synthesis Calendar"
                        })
                        .size(18.)
                        .family(view::semibold()),
                    );
                    if self.isolated_demo {
                        return;
                    }
                    ui.add_space(if compact { 0. } else { 16. });
                    if ui
                        .selectable_label(self.selected == Tab::Calendar, "Calendar")
                        .clicked()
                    {
                        target = Some(Tab::Calendar);
                    }
                    if self
                        .agenda
                        .review_header(ui, self.reports.evidence(&self.status), compact)
                    {
                        target = Some(Tab::Calendar);
                    }
                    if !compact
                        && ui
                            .selectable_label(self.selected == Tab::Accounts, "Accounts")
                            .clicked()
                    {
                        target = Some(Tab::Accounts);
                    }
                    ui.menu_button("Manage", |ui| {
                        for (tab, label) in [
                            (Tab::Accounts, "Accounts"),
                            (Tab::Routes, "Sync directions"),
                            #[cfg(not(feature = "mac-app-store"))]
                            (Tab::Devices, "Sync devices"),
                            (Tab::Migration, "Migration"),
                            (Tab::Health, "Sync health"),
                        ] {
                            if ui.selectable_label(self.selected == tab, label).clicked() {
                                target = Some(tab);
                                ui.close();
                            }
                        }
                        ui.separator();
                        if ui.button("Example calendar").clicked() {
                            self.agenda.switch(true);
                            target = Some(Tab::Calendar);
                            ui.close();
                        }
                        if ui.button("Assistant view demo").clicked() {
                            target = Some(Tab::Schedule);
                            ui.close();
                        }
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let pair = crate::health::paired(self.reports.evidence(&self.status));
                        let good = pair.is_some_and(|v| {
                            v["state"] == "current" && v["healthy"] == v["directions"]
                        });
                        let label = match pair {
                            _ if self.reports.problem.is_some() => "Check sync".into(),
                            Some(_v) if compact => "Sync".to_string(),
                            Some(v) if good => {
                                format!("{}  ·  {} in sync", field(v, "primary"), v["healthy"])
                            }
                            Some(_) => "Check sync".into(),
                            None => "Sync health".into(),
                        };
                        let color = if good {
                            view::PINE
                        } else if pair.is_some() || self.reports.problem.is_some() {
                            Color32::from_rgb(155, 87, 20)
                        } else {
                            view::MUTED
                        };
                        if ui
                            .add(
                                egui::Button::new(RichText::new(label).size(13.).color(color))
                                    .fill(if good { view::WASH } else { view::PAPER }),
                            )
                            .on_hover_text(self.reports.summary(&self.status))
                            .clicked()
                        {
                            target = Some(Tab::Health);
                        }
                    });
                });
            });
        if let Some(tab) = target {
            if self.selected == Tab::Devices && tab != Tab::Devices {
                self.devices.clear_private_fields();
            }
            self.selected = tab;
            self.notice = None;
            if tab == Tab::Schedule {
                if !self.demo_finished {
                    self.start(ctx, Job::Demo, "Opening examples", &["demo"]);
                }
            } else {
                self.refresh(ctx);
            }
            if tab == Tab::Health {
                self.start(
                    ctx,
                    Job::Model,
                    "Checking local model",
                    &["model", "status"],
                );
                self.start(
                    ctx,
                    Job::Service,
                    "Checking background startup",
                    &["service", "status"],
                );
            }
        }
    }

    fn samples(&mut self, ui: &mut Ui) {
        let prev = self.google.clone();
        ui.add_enabled_ui(!self.worker.pending.contains_key(&Job::Demo), |ui| {
            if !self.isolated_demo {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .selectable_label(!self.google.active, "All calendars")
                        .clicked()
                    {
                        self.google = Default::default();
                    }
                    if ui
                        .selectable_label(self.google.active, "Google Calendar demo")
                        .clicked()
                    {
                        self.google.active = true;
                    }
                });
            }
            if self.google.active {
                self.google.controls(ui);
            }
        });
        if prev != self.google {
            self.notice = None;
            self.demo.clear();
            self.demo_finished = false;
            let args = if self.google.active {
                self.google.args()
            } else {
                words(&["demo", "--scenario", &self.demo_scenario])
            };
            self.worker.start(
                ui.ctx(),
                Job::Demo,
                "Opening invented calendars",
                args,
                None,
            );
            return;
        }
        if self.google.active {
            if !self.demo.is_empty() {
                self.google.show(ui, &self.demo);
            } else if self.demo_finished && ui.button("Retry Google demo").clicked() {
                self.demo_finished = false;
                self.notice = None;
                self.worker.start(
                    ui.ctx(),
                    Job::Demo,
                    "Opening invented calendars",
                    self.google.args(),
                    None,
                );
            }
            return;
        }
        title(
            ui,
            "What can the assistant book?",
            "Explore invented appointments across Google, iCloud and Outlook. Each destination shows the title its scheduler may see.",
        );
        let cases = [
            ("normal", "Typical day"),
            ("wider", "A wider audience"),
            ("outage", "Local model unavailable"),
            ("move", "An appointment moves"),
            ("override", "Before the owner’s correction"),
        ];
        let previous = self.demo_scenario.clone();
        ui.horizontal_wrapped(|ui| {
            ui.strong("Example");
            ui.add_enabled_ui(!self.worker.pending.contains_key(&Job::Demo), |ui| {
                let selected = cases
                    .iter()
                    .find(|(id, _)| *id == self.demo_scenario)
                    .map_or("Typical day", |x| x.1);
                egui::ComboBox::from_id_salt("scenario")
                    .selected_text(selected)
                    .show_ui(ui, |ui| {
                        for (id, label) in cases {
                            ui.selectable_value(&mut self.demo_scenario, id.into(), label);
                        }
                    });
            });
            ui.checkbox(&mut self.details, "Show owner details");
        });
        if previous != self.demo_scenario {
            self.demo_finished = false;
            self.demo.clear();
            self.worker.start(
                ui.ctx(),
                Job::Demo,
                "Opening invented calendars",
                words(&["demo", "--scenario", &self.demo_scenario]),
                None,
            );
        }
        if !self.demo_finished {
            ui.horizontal(|ui| {
                ui.spinner();
                muted(ui, "Opening the sample schedule…");
            });
        } else if self.demo.is_empty() {
            if ui.button("Retry sample schedule").clicked() {
                self.demo_finished = false;
                self.start(ui.ctx(), Job::Demo, "Opening invented calendars", &["demo"]);
            }
        } else {
            view::schedule(ui, &self.demo, &mut self.target, "demo", self.details);
        }
        ui.add_space(14.);
        if primary(ui, "Connect a calendar account", true) {
            self.selected = Tab::Accounts;
            self.refresh(ui.ctx());
        }
    }

    fn accounts(&mut self, ui: &mut Ui) {
        title(
            ui,
            "Calendar accounts",
            "Connect the accounts that own the source events and the calendars where busy blocks will appear.",
        );
        let accounts = list(&self.status, "accounts").to_vec();
        #[cfg(feature = "mac-app-store")]
        ui.collapsing("Privacy policy", |ui| {
            ui.set_max_width(650.);
            for part in include_str!("../../../docs/mac-privacy.md")
                .trim()
                .split("\n\n")
            {
                if part.starts_with('#') {
                    ui.strong(part.trim_start_matches('#').trim());
                } else if part.contains("](mac-support.md)") {
                    ui.hyperlink_to(
                        "Synthesis Calendar support",
                        "https://github.com/synthesisengineering/synthesis-calendar-sync/issues",
                    );
                    muted(ui, "Keep private information out of public reports.");
                } else {
                    ui.label(part);
                }
            }
        });
        if !calendar_sync_providers::STORE_EDITION
            && self.status["migration"]["observation"] == true
        {
            muted(
                ui,
                "Observation is active. Google and Microsoft sign-in request calendar reading access.",
            );
        }
        if !accounts.is_empty() {
            card().show(ui, |ui| {
                ui.strong("Connected accounts");
                for account in &accounts {
                    let id = field(account, "id");
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!(
                            "{} · {}",
                            field(account, "name"),
                            provider_name(field(account, "provider"))
                        ));
                        if ui.button("Discover calendars").clicked() {
                            self.start(
                                ui.ctx(),
                                Job::Calendars(id.into()),
                                "Discovering calendars",
                                &["calendars", id],
                            );
                        }
                        if self.status["migration"]["observation"]==false
                            && matches!(field(account,"provider"),"google"|"outlook")
                            && ui.button("Authorize writing…").on_hover_text("Review the event write permission in your provider’s browser consent screen.").clicked() {
                            self.start(ui.ctx(),Job::AuthorizeWrites(id.into()),"Opening provider consent",&["authorize-writes",id]);
                        }
                        if ui.button("Disconnect").clicked() {
                            self.live_action = Some(Confirmation::Disconnect(id.into()));
                        }
                        if field(account, "provider").eq_ignore_ascii_case("outlook")
                            && ui.button("Review coworker verification").clicked() {
                            self.reader_consent = Some(id.into());
                        }
                    });
                    if self.reader_consent.as_deref() == Some(id) {
                        muted(ui, "On a work or school account, Microsoft can verify the named coworkers who may read scheduling guidance. Review this additional directory permission in your browser.");
                        let action = Job::AuthorizeReaders(id.into());
                        if primary(ui, "Review Microsoft permission", !self.worker.pending.contains_key(&action)) {
                            self.worker.start(ui.ctx(), action, "Reviewing Microsoft consent", words(&["authorize-readers", id]), None);
                        }
                        if ui.button("Cancel").clicked() {
                            self.reader_consent = None;
                        }
                    }
                    if let Some(data) = self.calendars.get(id) {
                        for cal in list(data, "calendars") {
                            ui.label(format!(
                                "{} · {}",
                                field(cal, "name"),
                                if cal.get("writable").and_then(Value::as_bool) == Some(true) {
                                    "Can write busy blocks"
                                } else {
                                    "Read only"
                                }
                            ));
                        }
                    }
                }
            });
        }
        ui.add_space(8.);
        if self.setup.connect(ui, &mut self.worker, &self.status) {
            self.selected = Tab::Calendar;
        }
    }

    fn choose_end(&mut self, ui: &mut Ui, source: bool) {
        let side = if source { "Source" } else { "Destination" };
        let (account, calendar) = if source {
            (&mut self.route.from, &mut self.route.from_calendar)
        } else {
            (&mut self.route.to, &mut self.route.to_calendar)
        };
        let accounts = list(&self.status, "accounts");
        ui.strong(side);
        let label = accounts
            .iter()
            .find(|a| field(a, "id") == account)
            .map(|a| field(a, "name"))
            .unwrap_or("Choose account");
        let previous = account.clone();
        egui::ComboBox::from_id_salt(("account", side))
            .selected_text(label)
            .show_ui(ui, |ui| {
                for a in accounts {
                    ui.selectable_value(
                        account,
                        field(a, "id").to_string(),
                        format!(
                            "{} · {}",
                            field(a, "name"),
                            provider_name(field(a, "provider"))
                        ),
                    );
                }
            });
        if *account != previous {
            calendar.clear();
            self.worker.start(
                ui.ctx(),
                Job::Calendars(account.clone()),
                "Discovering calendars",
                words(&["calendars", account]),
                None,
            );
        }
        if account.is_empty() {
            return;
        }
        if let Some(data) = self.calendars.get(account) {
            let calendars = list(data, "calendars");
            let label = calendars
                .iter()
                .find(|a| field(a, "id") == calendar)
                .map(|a| field(a, "name"))
                .unwrap_or("Choose calendar");
            egui::ComboBox::from_id_salt(("calendar", side))
                .selected_text(label)
                .show_ui(ui, |ui| {
                    for cal in calendars {
                        if source || cal.get("writable").and_then(Value::as_bool) == Some(true) {
                            ui.selectable_value(
                                calendar,
                                field(cal, "id").to_string(),
                                field(cal, "name"),
                            );
                        }
                    }
                });
        } else if ui.button("Load calendars").clicked() {
            self.worker.start(
                ui.ctx(),
                Job::Calendars(account.clone()),
                "Discovering calendars",
                words(&["calendars", account]),
                None,
            );
        }
    }

    fn mesh(&mut self, ui: &mut Ui) {
        muted(
            ui,
            "Choose calendars that should show each other’s availability. Each pair starts with two paused directions. Only Busy is shared. Preview and enable each direction separately.",
        );
        for account in list(&self.status, "accounts").to_vec() {
            let id = field(&account, "id");
            ui.push_id(id, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(format!(
                        "{} · {}",
                        field(&account, "name"),
                        provider_name(field(&account, "provider"))
                    ));
                    if ui
                        .add_enabled(
                            !self.worker.pending.contains_key(&Job::Calendars(id.into())),
                            egui::Button::new("Load calendars"),
                        )
                        .clicked()
                    {
                        self.start(
                            ui.ctx(),
                            Job::Calendars(id.into()),
                            "Discovering calendars",
                            &["calendars", id],
                        );
                    }
                });
                if let Some(record) = self.calendars.get(id) {
                    for calendar in list(record, "calendars") {
                        let key = format!("{}/{}", id, field(calendar, "id"));
                        let mut chosen = self.mesh_calendars.contains(&key);
                        let writable = calendar["writable"] == true;
                        let label = field(calendar, "name");
                        let text = if writable {
                            label.to_owned()
                        } else {
                            format!("{label} (read only)")
                        };
                        if ui
                            .add_enabled(writable, egui::Checkbox::new(&mut chosen, text))
                            .changed()
                        {
                            if chosen {
                                self.mesh_calendars.insert(key);
                            } else {
                                self.mesh_calendars.remove(&key);
                            }
                        }
                    }
                }
            });
        }
        let count = self.mesh_calendars.len();
        if count > 1 {
            muted(
                ui,
                format!(
                    "{count} calendars · {} possible directions",
                    count * (count - 1)
                ),
            );
        }
        if primary(
            ui,
            "Create paused routes",
            count >= 2 && !self.worker.pending.contains_key(&Job::Mesh),
        ) {
            let mut args = words(&["route", "mesh"]);
            for key in &self.mesh_calendars {
                args.extend(words(&["--calendar", key]));
            }
            self.worker
                .start(ui.ctx(), Job::Mesh, "Creating paused routes", args, None);
        }
    }

    fn new_route(&mut self, ui: &mut Ui) {
        egui::CollapsingHeader::new("Set up calendar routes")
            .default_open(list(&self.status, "routes").is_empty())
            .show(ui, |ui| {
                if list(&self.status, "accounts").is_empty() {
                    muted(
                        ui,
                        "Connect an account to choose source and destination calendars.",
                    );
                    if ui.button("Open accounts").clicked() {
                        self.selected = Tab::Accounts;
                    }
                    return;
                }
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut self.mesh_mode, true, "Two-way availability");
                    ui.selectable_value(&mut self.mesh_mode, false, "One direction");
                });
                if self.mesh_mode {
                    self.mesh(ui);
                    return;
                }
                self.choose_end(ui, true);
                self.choose_end(ui, false);
                self.route.rules.controls(ui);
                let r = &self.route;
                let ready = !r.from_calendar.is_empty()
                    && !r.to_calendar.is_empty()
                    && (r.from != r.to || r.from_calendar != r.to_calendar);
                if primary(
                    ui,
                    "Save route for preview",
                    ready && !self.worker.pending.contains_key(&Job::AddRoute),
                ) {
                    let from = format!("{}/{}", r.from, r.from_calendar);
                    let to = format!("{}/{}", r.to, r.to_calendar);
                    let mut args = words(&["route", "add", "--from", &from, "--to", &to]);
                    args.extend(r.rules.args());
                    self.worker
                        .start(ui.ctx(), Job::AddRoute, "Saving route", args, None);
                }
            });
    }

    fn routes(&mut self, ui: &mut Ui) {
        title(
            ui,
            "Calendar routes",
            "Choose which calendar receives a busy block. Preview a route to see the exact destination titles before enabling writes.",
        );
        let managed = self.status["migration"]["observation"] == false;
        if !managed {
            muted(
                ui,
                "Observation is read only. Use Migration to compare existing blocks and review the change to managed mode.",
            );
        }
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            self.new_route(ui);
        });
        let routes = list(&self.status, "routes").to_vec();
        if routes.is_empty() {
            if list(&self.status, "local_workers").is_empty() {
                muted(ui, "No calendar routes have been created.");
            } else if crate::health::paired(&self.status).is_some() {
                muted(
                    ui,
                    "Home and Travel share calendar sync. See Sync health for each direction. Avoid enabling the same direction twice.",
                );
            } else {
                muted(
                    ui,
                    "Separate jobs are configured on this Mac. See Sync health before adding routes here. Avoid enabling the same direction twice.",
                );
            }
        }
        for route in routes {
            ui.add_space(5.);
            ui.push_id(field(&route, "id"), |ui| {
                card().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    let id = field(&route, "id");
                    let enabled = route.get("enabled").and_then(Value::as_bool) == Some(true);
                    ui.strong(format!(
                        "{} to {}",
                        route_end(&route, "from"),
                        route_end(&route, "to")
                    ));
                    muted(
                        ui,
                        format!(
                            "{} · {}",
                            if !enabled {
                                "Paused"
                            } else if route["reviewed"] == false {
                                "Enabled · Review required for shared titles"
                            } else {
                                "Enabled"
                            },
                            view::human(field(&route, "policy"))
                        ),
                    );
                    let health = &route["health"];
                    if let Some(at) = health["at"].as_str() {
                        muted(
                            ui,
                            format!("{} · {}", view::human(field(health, "state")), at),
                        );
                    }
                    if let Some(message) = health["message"].as_str() {
                        ui.label(message);
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Preview route").clicked() {
                            self.preview = None;
                            self.start(
                                ui.ctx(),
                                Job::Preview(id.into()),
                                "Reading calendars for preview",
                                &["preview", id],
                            );
                        }
                        if ui.button("Review existing blocks").clicked() {
                            self.retirement.clear();
                            self.selected = Tab::Migration;
                            self.migration.review_route(id, ui.ctx(), &mut self.worker);
                        }
                        if enabled && managed && ui.button("Sync now").clicked() {
                            self.start(
                                ui.ctx(),
                                Job::Sync(id.into()),
                                "Synchronizing route",
                                &["sync", id],
                            );
                        }
                        if enabled && ui.button("Pause").clicked() {
                            self.start(
                                ui.ctx(),
                                Job::Pause(id.into()),
                                "Pausing route",
                                &["pause", id],
                            );
                        }
                        if ui.button("Edit sharing policy").clicked() {
                            self.edit_policy = Some((id.to_owned(), RulesForm::from_route(&route)));
                        }
                        self.retirement.control(ui, id, &mut self.worker);
                        if !enabled && ui.button("Remove route").clicked() {
                            self.live_action = Some(Confirmation::Remove(id.into()));
                        }
                    });
                    self.retirement.details(ui, id);
                    if let Some((edit_id, rules)) = &mut self.edit_policy
                        && edit_id == id
                    {
                        ui.separator();
                        rules.controls(ui);
                        if primary(
                            ui,
                            "Save policy and preview",
                            !self
                                .worker
                                .pending
                                .contains_key(&Job::SetPolicy(id.to_owned())),
                        ) {
                            let mut args = words(&["route", "policy", id]);
                            args.extend(rules.args());
                            self.worker.start(
                                ui.ctx(),
                                Job::SetPolicy(id.into()),
                                "Saving routing policy",
                                args,
                                None,
                            );
                        }
                        if ui.button("Cancel edit").clicked() {
                            self.edit_policy = None;
                        }
                    }
                    let excluded = list(&route, "excluded");
                    if !excluded.is_empty() {
                        ui.collapsing(format!("Excluded events ({})", excluded.len()), |ui| {
                            for source in excluded.iter().filter_map(Value::as_str) {
                                ui.horizontal_wrapped(|ui| {
                                    ui.monospace(source);
                                    if ui.button("Restore to route").clicked() {
                                        self.start(
                                            ui.ctx(),
                                            Job::EditEvent(id.into()),
                                            "Restoring event",
                                            &["route", "exclude", id, source, "--undo"],
                                        );
                                    }
                                });
                            }
                        });
                    }
                })
            });
        }
        if let Some(preview) = &self.preview {
            ui.add_space(10.);
            ui.heading(RichText::new("Proposed destination blocks").size(22.));
            for note in &preview.notices {
                muted(ui, note);
            }
            match preview.audience.get("Readers").and_then(Value::as_array) {
                Some(readers) if !readers.is_empty() => {
                    ui.collapsing(
                        format!("Verified title readers ({})", readers.len()),
                        |ui| {
                            for name in readers.iter().filter_map(Value::as_str) {
                                ui.label(name);
                            }
                        },
                    );
                }
                _ => muted(
                    ui,
                    "The provider could not verify each title reader. Shared blocks use Busy.",
                ),
            }
            if !preview.existing.is_empty() {
                egui::CollapsingHeader::new(format!("Review {} possible overlaps", preview.existing.len()))
                    .default_open(true).show(ui, |ui| {
                        muted(ui, "These times already contain an independent destination event. Matching times can be a coincidence. Exclude a source block if it would duplicate an existing appointment.");
                        for item in &preview.existing {
                            let source = field(item, "source_ref");
                            ui.push_id(source, |ui| ui.horizontal_wrapped(|ui| {
                                let range = Slot { start: field(item, "start").into(), end: field(item, "end").into(), all_day: item["all_day"] == true, ..Slot::default() };
                                ui.label(format!("{} · {} existing", view::dated_interval(&range), item["candidate_count"]));
                                if !source.is_empty() && ui.button("Exclude this source block").clicked() {
                                    self.worker.start(ui.ctx(), Job::EditEvent(preview.route.clone()), "Excluding source event", words(&["route", "exclude", &preview.route, source]), None);
                                }
                            }));
                        }
                    });
            }
            ui.checkbox(&mut self.details, "Show owner details");
            view::schedule(ui, &preview.rows, &mut self.target, "route", self.details);
            if self.details {
                ui.collapsing("Correct or exclude an event", |ui| {
                    let entries: Vec<_> = preview
                        .rows
                        .iter()
                        .filter(|row| !row.source_ref.is_empty())
                        .collect();
                    let label = |r: &Slot| format!("{} · {}", r.start, r.title);
                    let selected = entries
                        .iter()
                        .find(|r| r.source_ref == self.edit_ref)
                        .map_or_else(|| "Choose an event".to_string(), |r| label(r));
                    egui::ComboBox::from_id_salt("edit-event")
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            for row in &entries {
                                if ui.selectable_value(
                                    &mut self.edit_ref,
                                    row.source_ref.clone(),
                                    label(row),
                                ).changed() {
                                    self.edit_category.clear();
                                }
                            }
                        });
                    egui::ComboBox::from_id_salt("category")
                        .selected_text(if self.edit_category.is_empty() {
                            "Choose a correction".to_string()
                        } else {
                            view::human(&self.edit_category)
                        })
                        .show_ui(ui, |ui| {
                            for c in ["firm", "family", "flexible", "focus", "clear"] {
                                ui.selectable_value(
                                    &mut self.edit_category,
                                    c.into(),
                                    view::human(c),
                                );
                            }
                        });
                    let action = Job::EditEvent(preview.route.clone());
                    let selected = entries.iter().find(|r| r.source_ref == self.edit_ref);
                    let revision = selected.and_then(|r| r.correction_version.as_deref());
                    let can_correct = revision.is_some() || self.edit_category == "clear";
                    if let Some(r) = selected {
                        ui.label(&r.status);
                        if can_correct {
                            ui.label("Review and approve the updated preview before any title changes. Reader permissions still apply.");
                        } else {
                            ui.label("This calendar hasn’t supplied a revision. Refresh before correcting this event.");
                        }
                    }
                    let available = selected.is_some() && !self.worker.pending.contains_key(&action);
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(
                                available && can_correct && !self.edit_category.is_empty(),
                                egui::Button::new("Save correction"),
                            )
                            .clicked()
                        {
                            let mut args = words(&[
                                "route", "override", &preview.route, &self.edit_ref, &self.edit_category,
                            ]);
                            if let Some(version) = revision {
                                args.extend(words(&["--revision", version]));
                            }
                            self.worker.start(
                                ui.ctx(), action.clone(), "Saving event correction", args, None,
                            );
                        }
                        if ui
                            .add_enabled(available, egui::Button::new("Exclude from route"))
                            .clicked()
                        {
                            self.worker.start(
                                ui.ctx(),
                                action,
                                "Excluding source event",
                                words(&["route", "exclude", &preview.route, &self.edit_ref]),
                                None,
                            );
                        }
                    });
                });
            }
            let enabled = list(&self.status, "routes")
                .iter()
                .any(|r| field(r, "id") == preview.route && r["enabled"] == true);
            if !preview.approval.is_empty()
                && primary(
                    ui,
                    if enabled {
                        "Approve this preview again"
                    } else {
                        "Enable these calendar writes"
                    },
                    managed,
                )
            {
                self.live_action = Some(Confirmation::Enable(preview.route.clone()));
            }
        }
    }

    fn health(&mut self, ui: &mut Ui) {
        let paired = crate::health::paired(&self.status).is_some();
        ui.horizontal_wrapped(|ui| {
            ui.heading(RichText::new("Sync health").size(34.).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::view::primary(
                    ui,
                    "Refresh health",
                    !self.worker.pending.contains_key(&Job::Status),
                ) {
                    self.refresh(ui.ctx());
                    if paired && list(&self.status, "routes").is_empty() {
                        return;
                    }
                    self.start(
                        ui.ctx(),
                        Job::Model,
                        "Checking local model",
                        &["model", "status"],
                    );
                    self.start(
                        ui.ctx(),
                        Job::Service,
                        "Checking background startup",
                        &["service", "status"],
                    );
                }
            });
        });
        if self.reports.show_problem(ui, &self.status) {
            return;
        }
        if !paired {
            muted(
                ui,
                "Check the latest reports on this computer. Refreshing reads status without running a sync.",
            );
        }
        ui.add_space(7.);
        crate::health::local(ui, &self.status);
        if paired {
            self.agenda.review_health(ui);
            if ui.button("Review events and coverage").clicked() {
                self.agenda.open_review();
                self.selected = Tab::Calendar;
            }
            self.paired_editor.show(ui, &mut self.worker);
        }
        #[cfg(target_os = "macos")]
        if !self.isolated_demo
            && !self.unattended
            && self
                .worker
                .client
                .as_ref()
                .is_ok_and(|client| client.data_dir.is_none())
        {
            self.agenda.guest_health(ui);
        }
        crate::health::routes(ui, &self.status);
        if paired && list(&self.status, "routes").is_empty() {
            ui.collapsing("Other account settings", |ui| self.account_health(ui));
        } else {
            self.account_health(ui);
        }
    }

    fn account_health(&mut self, ui: &mut Ui) {
        self.setup.health(
            ui,
            &mut self.worker,
            &self.status,
            &self.model,
            &self.service,
        );
        ui.collapsing("Local sync record", |ui| {
            fields(ui, &self.status, 0);
        });
    }

    fn bridge_confirmation(&mut self, ctx: &Context) {
        let Some(action) = &self.live_action else {
            return;
        };
        let (heading, note, button) = match action {
            Confirmation::Enable(_) => (
                "Enable this route?",
                "Synthesis Calendar can create, update and remove its own busy blocks on this destination. The source events stay on their original calendar.",
                "Enable route",
            ),
            Confirmation::Remove(_) => (
                "Remove this route?",
                "Synthesis Calendar will remove this paused route and its own destination blocks. Original appointments stay on their calendars.",
                "Remove route",
            ),
            Confirmation::Disconnect(_) => (
                "Disconnect this account?",
                "Remove routes using this account first. Disconnecting removes its credentials, turns off any My Agenda reader using this account and removes its unmodified local export. Other copies may remain.",
                "Disconnect account",
            ),
        };
        let mut cancel = false;
        let mut enable = false;
        let modal =
            egui::Modal::new(egui::Id::new("calendar-action-confirmation")).show(ctx, |ui| {
                ui.set_max_width(390.);
                ui.heading(heading);
                match action {
                    Confirmation::Disconnect(account) => {
                        ui.strong(account);
                    }
                    Confirmation::Enable(id) | Confirmation::Remove(id) => {
                        if let Some(route) = list(&self.status, "routes")
                            .iter()
                            .find(|route| field(route, "id") == id)
                        {
                            ui.strong(format!(
                                "{} to {}",
                                route_end(route, "from"),
                                route_end(route, "to")
                            ));
                        }
                    }
                }
                ui.label(note);
                ui.horizontal(|ui| {
                    cancel = ui.button("Cancel").clicked();
                    enable = primary(ui, button, true);
                });
            });
        if cancel || modal.should_close() {
            self.live_action = None;
        }
        if enable && let Some(action) = self.live_action.take() {
            match action {
                Confirmation::Enable(id) => {
                    if let Some(preview) = &self.preview
                        && preview.route == id
                    {
                        self.worker.start(
                            ctx,
                            Job::Enable(id.clone()),
                            "Enabling route",
                            words(&["enable", &id, "--approval", &preview.approval]),
                            None,
                        );
                    }
                }
                Confirmation::Remove(id) => self.start(
                    ctx,
                    Job::Remove(id.clone()),
                    "Removing owned blocks",
                    &["route", "remove", &id, "--confirm"],
                ),
                Confirmation::Disconnect(id) => self.start(
                    ctx,
                    Job::Disconnect(id.clone()),
                    "Disconnecting account",
                    &["disconnect", &id],
                ),
            }
        }
    }

    fn finish(&mut self, ctx: &Context, result: Result<(), String>) {
        *self.outcome.lock().expect("smoke result") = Some(result);
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn check_capture(&mut self, ctx: &Context) {
        if !self.unattended && self.capture.is_none() {
            return;
        }
        if self.started.elapsed() > Duration::from_secs(120) {
            self.finish(
                ctx,
                Err("Timed out waiting for the first rendered sample schedule.".into()),
            );
            return;
        }
        let owner_calendar = self.selected == Tab::Calendar;
        if matches!(self.capture, Some(Capture::Sample(_)))
            && !(owner_calendar && self.agenda.sample)
        {
            self.finish(
                ctx,
                Err("The sample calendar is no longer selected.".into()),
            );
            return;
        }
        if !owner_calendar && self.demo_finished && self.demo.is_empty() {
            self.finish(
                ctx,
                Err(self
                    .notice
                    .as_ref()
                    .map_or("No sample rows returned.", |n| n.1.as_str())
                    .to_owned()),
            );
            return;
        }
        let ready = if self.selected == Tab::Health {
            if let Some((true, error)) = &self.notice {
                self.finish(ctx, Err(error.clone()));
                return;
            }
            !self.status.is_null() && !self.service.is_null() && !self.model.is_null()
        } else if self.selected == Tab::Migration {
            match self.migration.checked() {
                Ok(loaded) => loaded,
                Err(error) => {
                    self.finish(ctx, Err(error));
                    return;
                }
            }
        } else if self.selected == Tab::Routes {
            match self.retirement.checked() {
                Ok(loaded) => loaded,
                Err(error) => {
                    self.finish(ctx, Err(error));
                    return;
                }
            }
        } else if self.selected == Tab::Devices {
            match self.devices.checked() {
                Ok(loaded) => loaded,
                Err(error) => {
                    self.finish(ctx, Err(error));
                    return;
                }
            }
        } else if owner_calendar {
            match self.agenda.checked() {
                Ok(loaded) => loaded,
                Err(error) => {
                    self.finish(ctx, Err(error));
                    return;
                }
            }
        } else {
            !self.demo.is_empty()
        };
        if !ready {
            ctx.request_repaint_after(Duration::from_millis(120));
            return;
        }
        self.paint_frames += 1;
        if self.paint_frames >= 2 {
            if self.capture.is_none() {
                self.finish(ctx, Ok(()));
                return;
            }
            if !self.capture_sent {
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
                self.capture_sent = true;
            }
        }
        let image = ctx.input(|s| {
            s.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let (Some(image), Some(capture)) = (image, self.capture.as_ref()) {
            use image::ImageEncoder;
            let width = image.width() as u32;
            let height = image.height() as u32;
            let result = match capture {
                Capture::File(path) => {
                    let bytes: Vec<_> = image.pixels.iter().flat_map(|px| px.to_array()).collect();
                    image::save_buffer_with_format(
                        path,
                        &bytes,
                        width,
                        height,
                        image::ColorType::Rgba8,
                        image::ImageFormat::Png,
                    )
                }
                // Only the app framebuffer is exported. A pipe needs no file access entitlement.
                Capture::Sample(_) => {
                    let rgb: Vec<_> = image
                        .pixels
                        .iter()
                        .flat_map(|px| [px.r(), px.g(), px.b()])
                        .collect();
                    image::codecs::png::PngEncoder::new(std::io::stdout().lock()).write_image(
                        &rgb,
                        width,
                        height,
                        image::ExtendedColorType::Rgb8,
                    )
                }
            }
            .map_err(|e| e.to_string());
            self.finish(ctx, result);
        } else {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
    }
}

fn provider_name(id: &str) -> String {
    match id.to_lowercase().as_str() {
        "icloud" => "iCloud".into(),
        "google" => "Google".into(),
        "outlook" | "microsoft" => "Outlook".into(),
        _ => view::human(id),
    }
}

fn route_end(v: &Value, key: &str) -> String {
    v.get(key)
        .map(|value| {
            if let Some(s) = value.as_str() {
                return s.to_string();
            }
            ["account", "calendar"]
                .iter()
                .filter_map(|k| value.get(k).and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(" / ")
        })
        .unwrap_or_default()
}

fn fields(ui: &mut Ui, v: &Value, depth: usize) {
    match v {
        Value::Null => muted(ui, "Waiting for status…"),
        Value::Object(map) => {
            if map.is_empty() {
                muted(ui, "No activity recorded.");
            }
            for (k, val) in map {
                if val.is_null() || depth > 3 {
                    continue;
                }
                let label = view::human(k);
                if val.is_object() || val.is_array() {
                    ui.push_id(k, |ui| {
                        ui.collapsing(label, |ui| fields(ui, val, depth + 1));
                    });
                } else {
                    ui.label(format!(
                        "{} · {}",
                        label,
                        val.as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| val.to_string())
                    ));
                }
            }
        }
        Value::Array(list) => {
            if list.is_empty() {
                muted(ui, "None");
            }
            for item in list {
                fields(ui, item, depth + 1);
            }
        }
        value => {
            ui.label(
                value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string()),
            );
        }
    }
}

impl eframe::App for Desktop {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        for reply in self.worker.completed() {
            self.apply_reply(ctx, reply);
        }
        if !self.isolated_demo
            && !self.unattended
            && self
                .worker
                .client
                .as_ref()
                .is_ok_and(|c| c.data_dir.is_none())
        {
            self.agenda.tick_review(ctx, &mut self.worker);
        }
        if !self.isolated_demo
            && (self.selected == Tab::Health || !list(&self.status, "local_workers").is_empty())
        {
            if self.last_refresh.elapsed() >= Duration::from_secs(60) {
                self.refresh(ctx);
            }
            ctx.request_repaint_after(Duration::from_secs(15));
        }
        if !self.isolated_demo
            && !self.unattended
            && self.worker.client.as_ref().is_ok_and(|c| c.replaced())
        {
            crate::upgrade::notice(ctx, self.agenda.has_local_draft());
        }
        self.reports.expire(chrono::Utc::now().timestamp());
        self.header(ctx);
        if !self.isolated_demo
            && !self.unattended
            && self.worker.client.as_ref().is_ok_and(|c| !c.replaced())
        {
            self.agenda
                .reminder_bar(ctx, &mut self.worker, self.selected == Tab::Calendar);
        }
        if self.selected == Tab::Calendar {
            if !self.isolated_demo
                && let Some(action) = self.agenda.review_panel(
                    ctx,
                    &mut self.worker,
                    self.reports.evidence(&self.status),
                )
            {
                match action {
                    "health" => {
                        self.selected = Tab::Health;
                        self.refresh(ctx);
                    }
                    "accounts" => self.selected = Tab::Accounts,
                    "migration" => self.selected = Tab::Migration,
                    _ => self.refresh(ctx),
                }
            }
            egui::CentralPanel::default()
                .frame(Frame::new().fill(Color32::WHITE))
                .show(ctx, |ui| {
                    if let Some((error, message)) = &self.notice {
                        ui.horizontal_wrapped(|ui| {
                            ui.add_space(14.);
                            ui.colored_label(
                                if *error {
                                    Color32::DARK_RED
                                } else {
                                    view::PINE
                                },
                                message,
                            );
                        });
                    }
                    if self.initial_status && !self.agenda.sample {
                        ui.centered_and_justified(|ui| {
                            if self.worker.pending.contains_key(&Job::Status) {
                                ui.spinner();
                            } else if ui.button("Retry calendar connections").clicked() {
                                self.notice = None;
                                self.refresh(ctx);
                            }
                        });
                    } else if !self.agenda.sample
                        && !self.isolated_demo
                        && !self.agenda.has_device_selection()
                        && list(&self.status, "accounts").is_empty()
                        && crate::health::paired(&self.status).is_none()
                        && self.setup.show_welcome()
                    {
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            if self.setup.welcome(ui, &mut self.worker, &self.status) {
                                self.agenda.switch(true);
                            }
                        });
                    } else {
                        self.agenda.ui(
                            ui,
                            &mut self.worker,
                            !list(&self.status, "accounts").is_empty(),
                            crate::health::paired(&self.status).is_some(),
                        );
                    }
                });
            self.check_capture(ctx);
            return;
        }
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(view::PAPER)
                    .inner_margin(Margin::symmetric(24, 20)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if let Some((error, message)) = &self.notice {
                            let color = if *error {
                                Color32::from_rgb(116, 57, 28)
                            } else {
                                view::PINE
                            };
                            ui.horizontal_wrapped(|ui| {
                                ui.colored_label(color, message);
                            });
                        }
                        for label in self.worker.pending.values() {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                muted(ui, label);
                            });
                        }
                        if matches!(self.selected, Tab::Routes | Tab::Migration | Tab::Devices)
                            && !list(&self.status, "local_workers").is_empty()
                        {
                            ui.horizontal_wrapped(|ui| {
                                muted(ui, self.reports.summary(&self.status));
                                if ui.button("View sync health").clicked() {
                                    self.devices.clear_private_fields();
                                    self.selected = Tab::Health;
                                    self.refresh(ctx);
                                    self.start(
                                        ctx,
                                        Job::Model,
                                        "Checking local model",
                                        &["model", "status"],
                                    );
                                    self.start(
                                        ctx,
                                        Job::Service,
                                        "Checking background startup",
                                        &["service", "status"],
                                    );
                                }
                            });
                        }
                        match self.selected {
                            Tab::Calendar => unreachable!("dedicated calendar layout"),
                            Tab::Schedule => self.samples(ui),
                            Tab::Accounts => self.accounts(ui),
                            Tab::Routes => self.routes(ui),
                            Tab::Migration => self.migration.ui(
                                ui,
                                &self.status,
                                &mut self.worker,
                                &mut self.retirement,
                            ),
                            Tab::Devices => self.devices.ui(ui, &self.status, &mut self.worker),
                            Tab::Health => self.health(ui),
                        }
                    });
            });
        self.bridge_confirmation(ctx);
        self.check_capture(ctx);
    }
}

#[cfg(test)]
mod status_tests {
    use super::*;
    use crate::test_ui::Screen;
    use serde_json::json;

    fn report(instant: i64) -> Value {
        let now = chrono::DateTime::from_timestamp(instant, 0).unwrap();
        let time = now.to_rfc3339();
        let routes = (0..7)
            .map(|i| json!({"state":"current","from":"Example","to":format!("Test {i}")}))
            .collect::<Vec<_>>();
        json!({"accounts":[],"routes":[],"local_workers":[{
            "kind":"paired", "primary":"Home", "state":"current", "healthy":7, "directions":7,
            "checked_at":time, "expires":(now+chrono::Duration::minutes(15)).to_rfc3339(),
            "devices":[{"name":"Home","state":"primary","at":time},{"name":"Travel","state":"standby","at":time}],
            "routes":routes, "missing":0, "duplicates":0
        }]})
    }

    #[test]
    fn sleep_and_standby_expiry_require_fresh_evidence_after_resume() {
        let now = 1_790_000_000;
        let stamp = |t| json!(chrono::DateTime::from_timestamp(t, 0).unwrap().to_rfc3339());
        let mut data = report(now);
        data["local_workers"][0]["devices"][1]["at"] = stamp(now - 899);
        let mut reading = crate::health::Reading::default();
        let status = reading.receive(Ok(data), now).unwrap();
        assert!(reading.problem.is_none());
        reading.expire(now + 1);
        assert!(reading.evidence(&status).is_null());
        reading.receive(Ok(status), now + 10).unwrap();
        assert!(
            reading.problem.is_some(),
            "re-reading an old report does not renew it"
        );
        let mut fresh = report(now);
        fresh["local_workers"][0]["expires"] = stamp(now + 50);
        reading.receive(Ok(fresh), now + 11).unwrap();
        assert!(reading.problem.is_none());
        reading.expire(now + 50);
        assert!(reading.problem.is_some());
        reading.expire(now + 45);
        assert!(
            reading.problem.is_some(),
            "clock rollback cannot renew a lease"
        );
        reading.receive(Ok(report(now)), now + 55).unwrap();
        reading.expire(now + 54);
        assert!(reading.problem.is_some());
    }

    #[test]
    fn inconsistent_positive_report_never_confirms_coverage_or_hides_a_failure() {
        let mut reading = crate::health::Reading::default();
        let now = 1_790_000_000;
        for (field, bad) in [
            ("primary", json!("Travel")),
            ("devices", json!([])),
            ("healthy", json!(6)),
            ("directions", json!(8)),
            ("routes", json!([])),
            ("expires", Value::Null),
            ("duplicates", json!(1)),
            ("missing", json!(1)),
            ("checked_at", json!("invalid")),
        ] {
            let mut broken = report(now);
            broken["local_workers"][0][field] = bad;
            assert!(reading.receive(Ok(broken), now).is_err(), "{field}");
            assert!(reading.problem.is_some());
        }
        let mut failure = report(now);
        let job = &mut failure["local_workers"][0];
        job["state"] = json!("failed");
        job["checked_at"] = Value::Null;
        let status = reading.receive(Ok(failure), now).unwrap();
        assert!(reading.problem.is_none());
        assert!(reading.summary(&status).contains("scheduled check failed"));
    }

    #[test]
    fn new_routes_default_to_two_way_but_require_explicit_setup() {
        let profile = tempfile::tempdir().unwrap();
        let ctx = Context::default();
        let mut app = Desktop::new(
            &ctx,
            Options {
                smoke_test: true,
                data_dir: Some(profile.path().into()),
                ..Default::default()
            },
            Default::default(),
        );
        app.worker = Screen::new().worker;
        app.status = json!({"accounts":[{"id":"sample","name":"Sample"}],"routes":[]});
        let mut screen = Screen::new();
        screen.frame(None, |ui, _| app.new_route(ui));
        assert!(app.mesh_mode && screen.has("Two-way availability"));
        assert!(screen.has("Create paused routes") && app.mesh_calendars.is_empty());
        screen.frame(Some("One direction"), |ui, _| app.new_route(ui));
        assert!(!app.mesh_mode && screen.has("Save route for preview"));
        assert!(app.worker.last_args.is_none());
    }

    #[test]
    fn failed_read_retires_the_green_badge_until_a_complete_retry() {
        let profile = tempfile::tempdir().unwrap();
        let ctx = Context::default();
        let mut app = Desktop::new(
            &ctx,
            Options {
                smoke_test: true,
                data_dir: Some(profile.path().into()),
                ..Default::default()
            },
            Default::default(),
        );
        app.worker = Screen::new().worker;
        let mut screen = Screen::new();
        screen.events(vec![], |ctx, _| view::style(ctx));
        let read = |app: &mut Desktop, value| {
            app.apply_reply(
                &ctx,
                Reply {
                    job: Job::Status,
                    value,
                },
            )
        };
        read(&mut app, Ok(report(chrono::Utc::now().timestamp())));
        screen.events(vec![], |ctx, _| app.header(ctx));
        assert!(screen.has("7 in sync"));
        for value in [
            Err("Unable to read reports".into()),
            Ok(json!({"accounts":[],"routes":[]})),
        ] {
            read(&mut app, value);
            screen.events(vec![], |ctx, _| app.header(ctx));
            assert!(!screen.has("7 in sync"));
            assert!(screen.has("Check sync"));
            screen.frame(None, |ui, _| app.health(ui));
            assert!(screen.has("Coverage unconfirmed"));
            assert!(!screen.has("up to date"));
            assert!(crate::health::paired(&app.status).is_some());
        }
        screen.frame(Some("Refresh health"), |ui, _| app.health(ui));
        assert_eq!(app.worker.last_args, Some(words(&["status"])));
        assert_eq!(app.worker.pending.len(), 1);
        read(&mut app, Ok(report(chrono::Utc::now().timestamp())));
        screen.events(vec![], |ctx, _| app.header(ctx));
        assert!(screen.has("7 in sync"));
    }
}
