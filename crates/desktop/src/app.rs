use crate::agenda::Agenda;
use crate::client::{Job, Options, Reply, StartView, Worker, words};
use crate::migration::{Devices, Migration};
use crate::retirement::Retirement;
use crate::view::{self, Slot, card, field, input, list, muted, primary, title};
use eframe::egui::{self, Color32, Context, Frame, Margin, RichText, Ui};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zeroize::{Zeroize, Zeroizing};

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
struct AccountForm {
    provider: usize,
    name: String,
    client_id: String,
    username: String,
    secret: String,
    verify_readers: bool,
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
                "Enter the provider identities of everyone permitted to read titles, separated by commas. Calendar Sync checks the destination’s actual readers before sharing either detail.",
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
    last_refresh: Instant,
    model: Value,
    setup_model: String,
    service: Value,
    calendars: BTreeMap<String, Value>,
    account: AccountForm,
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
    capture: Option<PathBuf>,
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
        worker.start(
            ctx,
            Job::Demo,
            "Opening invented calendars",
            if isolated_demo {
                options.google.args()
            } else {
                words(&["demo"])
            },
            None,
        );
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
            agenda: Agenda::default(),
            migration: Migration::new(options.view),
            devices: Devices::default(),
            initial_status: true,
            demo: Vec::new(),
            demo_finished: false,
            demo_scenario: "normal".into(),
            google: options.google,
            isolated_demo,
            details: false,
            status: Value::Null,
            last_refresh: Instant::now(),
            model: Value::Null,
            setup_model: "qwen2.5:1.5b".into(),
            service: Value::Null,
            calendars: BTreeMap::new(),
            account: AccountForm::default(),
            reader_consent: None,
            route: RouteForm::default(),
            mesh_mode: false,
            mesh_calendars: BTreeSet::new(),
            edit_policy: None,
            preview: None,
            retirement: Retirement::default(),
            startup_retirement: options.retirement_route,
            target: String::new(),
            notice: None,
            live_action: None,
            edit_ref: String::new(),
            edit_category: "firm".into(),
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
        if let Job::Agenda(request) = &reply.job {
            self.agenda.accept(request, reply.value);
            return;
        }
        if let Job::Rename = &reply.job {
            self.agenda.renamed(reply.value);
            return;
        }
        if matches!(reply.job, Job::Demo) {
            self.demo_finished = true;
        }
        let value = match reply.value {
            Ok(v) => v,
            Err(err) => {
                if matches!(reply.job, Job::Status) {
                    self.status = Value::Null;
                    if self.startup_retirement.take().is_some() {
                        self.retirement.failed(err.clone());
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
                if self.initial_status
                    && !self.unattended
                    && self.capture.is_none()
                    && !list(&value, "accounts").is_empty()
                {
                    self.agenda.switch(false);
                }
                self.initial_status = false;
                self.status = value;
            }
            #[cfg(target_os = "macos")]
            Job::DeviceCalendars => unreachable!(),
            Job::Agenda(_)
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
            Job::DeviceStatus | Job::DeviceProfile | Job::DevicePairCode => unreachable!(),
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
            Job::Model => self.model = value,
            Job::SetupModel => {
                self.model = value;
                message = Some("Model download finished. Calendar Sync can use supported models on this computer.".into());
            }
            Job::Service => self.service = value,
            Job::Connect => {
                message =
                    Some("Account connected. Discover its calendars to choose a route.".to_owned());
                self.account = AccountForm::default();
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
                message = Some("Removed. Local settings have been refreshed.".into());
                self.refresh(ctx);
            }
            Job::SetPolicy(route) | Job::EditEvent(route) => {
                self.preview = None;
                self.edit_policy = None;
                self.edit_ref.clear();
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
                        "Background startup enabled."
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
        egui::TopBottomPanel::top("header")
            .frame(
                Frame::new()
                    .fill(view::PINE)
                    .inner_margin(Margin::symmetric(24, 13)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Synthesis Calendar Sync")
                            .color(Color32::WHITE)
                            .size(19.)
                            .strong(),
                    );
                });
            });
        if self.isolated_demo {
            return;
        }
        egui::TopBottomPanel::top("navigation")
            .frame(
                Frame::new()
                    .fill(view::WASH)
                    .inner_margin(Margin::symmetric(18, 7)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (tab, label) in [
                        (Tab::Calendar, "Calendar"),
                        (Tab::Schedule, "Assistant view"),
                        (Tab::Accounts, "Accounts"),
                        (Tab::Routes, "Routes"),
                        (Tab::Migration, "Migration"),
                        (Tab::Devices, "Sync devices"),
                        (Tab::Health, "Sync health"),
                    ] {
                        if ui.selectable_label(self.selected == tab, label).clicked() {
                            if self.selected == Tab::Devices && tab != Tab::Devices {
                                self.devices.clear_private_fields();
                            }
                            self.selected = tab;
                            self.notice = None;
                            if tab != Tab::Schedule {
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
                });
            });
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
        if self.status["migration"]["observation"] == true {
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
        card().show(ui, |ui| {
            ui.set_max_width(640.);
            ui.heading(RichText::new("Connect an account").size(22.));
            ui.horizontal_wrapped(|ui| {
                for (idx, name) in ["Google", "Outlook", "iCloud"].iter().enumerate() {
                    if ui
                        .selectable_label(self.account.provider == idx, *name)
                        .clicked()
                        && idx != self.account.provider
                    {
                        self.account.secret.zeroize();
                        self.account.client_id.clear();
                        self.account.username.clear();
                        self.account.verify_readers = false;
                        self.account.provider = idx;
                    }
                }
            });
            input(
                ui,
                "Account name",
                &mut self.account.name,
                "For example, Consulting",
                false,
            );
            if self.account.provider == 2 {
                input(
                    ui,
                    "Apple Account email",
                    &mut self.account.username,
                    "Email used for iCloud",
                    false,
                );
                input(
                    ui,
                    "App-specific password",
                    &mut self.account.secret,
                    "Generated in your Apple Account",
                    true,
                );
                ui.hyperlink_to("Manage Apple Account app-specific passwords", "https://account.apple.com/");
            } else {
                let google = self.account.provider == 0;
                let configured = if google { option_env!("SCS_GOOGLE_CLIENT_ID") } else { option_env!("SCS_MICROSOFT_CLIENT_ID") }.is_some_and(|id| !id.is_empty());
                let registration = |ui: &mut Ui| {
                    input(ui, "Application client ID", &mut self.account.client_id, "Registered desktop application ID", false);
                    if google {
                        input(ui, "Desktop client secret", &mut self.account.secret, "From the Google desktop OAuth client", true);
                    }
                };
                if configured {
                    ui.collapsing("Use a different application registration", registration);
                } else {
                    muted(ui, "This build uses your organization’s application registration. Enter its desktop client ID to sign in.");
                    let mut registration = registration;
                    registration(ui);
                }
                muted(ui, "Continue in your browser to authorize calendar access.");
                if self.account.provider == 1 {
                    ui.checkbox(&mut self.account.verify_readers, "Verify named coworkers for booking guidance");
                    muted(ui, "Work or school accounts can grant directory access to identify title readers. Busy-only routes work with calendar access alone.");
                }
            }
            let name = self.account.name.trim();
            let valid_name = !name.is_empty() && name.chars().count() <= 80 && !name.contains('/') && !name.chars().any(char::is_control);
            if !name.is_empty() && !valid_name {
                muted(ui, "Use up to 80 characters with no slash or control character.");
            }
            let ready = valid_name
                && if self.account.provider == 2 {
                    !self.account.username.trim().is_empty() && !self.account.secret.is_empty()
                } else {
                    true
                };
            if primary(
                ui,
                if self.account.provider == 2 {
                    "Connect to iCloud"
                } else {
                    "Continue to sign in"
                },
                ready && !self.worker.pending.contains_key(&Job::Connect),
            ) {
                let provider = ["google", "outlook", "icloud"][self.account.provider];
                let mut args = words(&["connect", provider, "--name", self.account.name.trim()]);
                if !self.account.client_id.trim().is_empty() {
                    args.extend(words(&["--client-id", self.account.client_id.trim()]));
                }
                if provider == "icloud" {
                    args.extend(words(&["--username", self.account.username.trim()]));
                }
                if provider == "outlook" && self.account.verify_readers {
                    args.push("--verify-readers".into());
                }
                let secret = (!self.account.secret.is_empty())
                    .then(|| Zeroizing::new(std::mem::take(&mut self.account.secret)));
                if secret.is_some() {
                    args.push("--secret-stdin".into());
                }
                self.worker
                    .start(ui.ctx(), Job::Connect, "Connecting account", args, secret);
            }
        });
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
            "Select each calendar where you can write. Calendar Sync creates a Busy-only route in each direction. You can preview and enable them individually.",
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
                    ui.selectable_value(&mut self.mesh_mode, false, "One direction");
                    ui.selectable_value(&mut self.mesh_mode, true, "All selected calendars");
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
                                ui.selectable_value(
                                    &mut self.edit_ref,
                                    row.source_ref.clone(),
                                    label(row),
                                );
                            }
                        });
                    egui::ComboBox::from_id_salt("category")
                        .selected_text(view::human(&self.edit_category))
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
                    let available =
                        !self.edit_ref.is_empty() && !self.worker.pending.contains_key(&action);
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(available, egui::Button::new("Save correction"))
                            .clicked()
                        {
                            self.worker.start(
                                ui.ctx(),
                                action.clone(),
                                "Saving event correction",
                                words(&[
                                    "route",
                                    "override",
                                    &preview.route,
                                    &self.edit_ref,
                                    &self.edit_category,
                                ]),
                                None,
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
        title(
            ui,
            "Sync health",
            "Check the latest reports on this computer. Refreshing reads status without running a sync.",
        );
        ui.horizontal_wrapped(|ui| {
            if ui.button("Refresh health").clicked() {
                self.refresh(ui.ctx());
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
        crate::health::local(ui, &self.status);
        crate::health::routes(ui, &self.status);
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.strong("Private event classification");
            if self.model["available"] == true {
                ui.label(format!("Using {} on this computer", field(&self.model, "model")));
            } else if !self.model.is_null() {
                muted(ui, "Calendar Sync shares a Busy block when it cannot classify an event locally.");
            }
            let supported = list(&self.model, "supported");
            ui.collapsing("Set up a local model", |ui| {
                muted(ui, "Run Ollama on this computer, then choose a model. Downloading its weights uses your internet connection. Event titles and notes are classified on this computer.");
                ui.hyperlink_to("Download Ollama", "https://ollama.com/download");
                egui::ComboBox::from_id_salt("setup-model")
                    .selected_text(&self.setup_model)
                    .show_ui(ui, |ui| {
                        for name in supported.iter().filter_map(Value::as_str) {
                            ui.selectable_value(&mut self.setup_model, name.to_owned(), name);
                        }
                    });
                if primary(ui, "Download selected model", !supported.is_empty() && !self.worker.pending.contains_key(&Job::SetupModel)) {
                    self.worker.start(ui.ctx(), Job::SetupModel, "Downloading model to local Ollama", words(&["model", "setup", "--model", &self.setup_model]), None);
                }
            });
        });
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.strong("Background sync for account routes");
            if self.service.is_null() {
                muted(ui, "Checking this user’s startup settings…");
            } else if self.service["registered"] == true {
                ui.label("Registered for this user session.");
            } else if self.service["installed"] == true {
                ui.label("Startup is configured. Use Start at sign-in to register it again.");
            } else {
                ui.label("Account routes have no startup job. Separate single-Mac jobs keep their own schedules.");
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button("Start at sign-in").clicked() {
                self.start(
                    ui.ctx(),
                    Job::SetService(true),
                    "Installing background startup",
                    &["service", "install"],
                );
            }
            if ui.button("Remove background startup").clicked() {
                self.start(
                    ui.ctx(),
                    Job::SetService(false),
                    "Removing background startup",
                    &["service", "uninstall"],
                );
            }
        });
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
                "Calendar Sync can create, update and remove its own busy blocks on this destination. The source events stay on their original calendar.",
                "Enable route",
            ),
            Confirmation::Remove(_) => (
                "Remove this route?",
                "Calendar Sync will remove this paused route and its own destination blocks. Original appointments stay on their calendars.",
                "Remove route",
            ),
            Confirmation::Disconnect(_) => (
                "Disconnect this account?",
                "This removes its stored credentials. Remove any routes that use the account before disconnecting it.",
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
        if let (Some(image), Some(path)) = (image, self.capture.as_ref()) {
            let bytes: Vec<_> = image.pixels.iter().flat_map(|px| px.to_array()).collect();
            let result = image::save_buffer_with_format(
                path,
                &bytes,
                image.width() as u32,
                image.height() as u32,
                image::ColorType::Rgba8,
                image::ImageFormat::Png,
            )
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
            && (self.selected == Tab::Health || !list(&self.status, "local_workers").is_empty())
        {
            if self.last_refresh.elapsed() >= Duration::from_secs(60) {
                self.refresh(ctx);
            }
            ctx.request_repaint_after(Duration::from_secs(15));
        }
        self.header(ctx);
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
                        if matches!(
                            self.selected,
                            Tab::Calendar | Tab::Routes | Tab::Migration | Tab::Devices
                        ) && !list(&self.status, "local_workers").is_empty()
                        {
                            ui.horizontal_wrapped(|ui| {
                                muted(ui, crate::health::summary(&self.status));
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
                            Tab::Calendar => self.agenda.ui(
                                ui,
                                &mut self.worker,
                                !list(&self.status, "accounts").is_empty(),
                            ),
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
