//! The same setup and recovery actions serve the first day and Settings.
//! Opening a panel never initiates a grant, sync, or scheduler change.
use crate::{
    client::{Job, Worker, words},
    view::{card, field, input, list, muted, primary},
};
use eframe::egui::{self, RichText, Ui};
use serde_json::{Value, json};
use zeroize::{Zeroize, Zeroizing};

#[derive(Default)]
pub struct Setup {
    provider: usize,
    alias: String,
    apple: String,
    password: Zeroizing<String>,
    device: bool,
    service_confirmation: Option<bool>,
    report_open: bool,
    confirm_remove: bool,
    downloading: bool,
    clear_model: bool,
}

const GOOGLE: usize = 0;
const MICROSOFT: usize = 1;
const ICLOUD: usize = 2;

fn registered(provider: usize) -> bool {
    if calendar_sync_providers::STORE_EDITION {
        return provider == ICLOUD;
    }
    let present = |opt: Option<&str>| opt.is_some_and(|s| !s.trim().is_empty());
    match provider {
        GOOGLE => {
            present(option_env!("SCS_GOOGLE_CLIENT_ID"))
                && present(option_env!("SCS_GOOGLE_DESKTOP_SECRET"))
        }
        MICROSOFT => present(option_env!("SCS_MICROSOFT_CLIENT_ID")),
        ICLOUD => true,
        _ => false,
    }
}

pub(crate) fn google_registered() -> bool {
    registered(GOOGLE)
}

impl Setup {
    pub fn connected(&mut self, _result: &Value) {
        *self = Self::default();
    }

    pub fn show_welcome(&self) -> bool {
        !self.device
    }

    pub fn welcome(&mut self, ui: &mut Ui, worker: &mut Worker, status: &Value) -> bool {
        self.connect(ui, worker, status);
        ui.add_space(8.);
        let mut sample = false;
        ui.horizontal_wrapped(|ui| {
            if ui.link("Try a sample").clicked() {
                self.password.zeroize();
                sample = true;
            }
            muted(ui, "Explore an invented day without signing in.");
        });
        sample
    }

    fn valid_alias(&self, status: &Value) -> bool {
        let alias = self.alias.trim();
        !alias.is_empty()
            && alias.chars().count() <= 80
            && !alias.starts_with('-')
            && !alias.contains('/')
            && !alias.chars().any(char::is_control)
            && !list(status, "accounts")
                .iter()
                .any(|a| field(a, "id") == alias)
    }

    fn request(&mut self) -> (Vec<String>, Option<Zeroizing<String>>) {
        let mut args = words(&["connect", ["google", "outlook", "icloud"][self.provider]]);
        let secret = if self.provider == ICLOUD {
            args.extend(words(&[
                "--secret-stdin",
                &format!("--username={}", self.apple.trim()),
            ]));
            Some(std::mem::take(&mut self.password))
        } else {
            None
        };
        args.push(format!("--name={}", self.alias.trim()));
        (args, secret)
    }

    pub fn connect(&mut self, ui: &mut Ui, worker: &mut Worker, status: &Value) -> bool {
        #[cfg(target_os = "macos")]
        let mut device = false;
        #[cfg(not(target_os = "macos"))]
        let device = false;
        let waiting = worker.pending.contains_key(&Job::Connect);
        card().show(ui,|ui|{
            ui.set_max_width(650.);
            ui.heading(RichText::new("Connect a calendar").size(24.).strong());
            muted(ui,"See your day first. A new connection never turns on copying. Preview and approve each direction separately.");
            #[cfg(target_os="macos")]
            if status["disposable_calendars"]!=true {
                ui.separator();
                ui.strong("Calendars on this Mac");
                muted(ui,if calendar_sync_providers::STORE_EDITION {"Select calendars configured in System Settings, including work accounts. View invitations and edit individual personal appointments on writable calendars. macOS asks for full access."}else{"macOS asks for full calendar access even to read events. Choose which calendars to view. This reader cannot edit events."});
                if primary(ui,"Choose calendars on this Mac",!waiting && !worker.pending.contains_key(&Job::DeviceCalendars)){
                    self.password.zeroize();
                    self.device=true;
                    device=true;
                    worker.start(ui.ctx(), Job::DeviceCalendars, "Checking calendar access",words(&["mac","list"]),None);
                }
                muted(ui,"If access was denied, open System Settings → Privacy & Security → Calendars, allow access and try again.");
            }
            ui.separator();
            if calendar_sync_providers::STORE_EDITION {
                ui.strong("Optional iCloud sync");
                muted(ui,"Only connect here to manage automatic busy blocks. To see or edit appointments, choose calendars on this Mac above.");
            }
            ui.add_enabled_ui(!waiting,|ui|{
                if calendar_sync_providers::STORE_EDITION && !registered(self.provider) {
                    self.provider=(0..=ICLOUD).find(|&i|registered(i)).unwrap_or(ICLOUD);
                }
                ui.horizontal_wrapped(|ui|{
                    for (index,label) in ["Google","Microsoft","iCloud"].into_iter().enumerate(){
                        if calendar_sync_providers::STORE_EDITION && !registered(index) { continue; }
                        if ui.selectable_value(&mut self.provider,index,label).changed(){
                            self.password.zeroize();
                            self.apple.clear();
                        }
                    }
                });
                if !registered(self.provider) {
                    muted(ui,"The publisher hasn’t enabled this sign-in in this build. Choose another connection or install a version with this provider enabled.");
                    return;
                }
                input(ui,"Name on this device",&mut self.alias,"For example, Work",false);
                let valid=self.valid_alias(status);
                if !self.alias.trim().is_empty() && !valid {
                    muted(ui,"Choose a unique name up to 80 characters. Avoid slashes, control characters and a leading dash.");
                }
                let mut ready=valid;
                if self.provider==ICLOUD{
                    muted(ui,"Remote iCloud uses CalDAV. It needs an app-specific password and can access writable calendars. The password goes in the system credential store. Never enter your Apple Account password.");
                    input(ui,"Apple Account email",&mut self.apple,"Email for iCloud",false);
                    input(ui,"App-specific password",&mut self.password,"Generated in your Apple Account",true);
                    ui.hyperlink_to("Manage app-specific passwords","https://account.apple.com/");
                    ready &= self.apple.trim().contains('@') && !self.password.is_empty();
                }else{
                    muted(ui,"Your browser will ask for calendar reading access. Check the signed-in account and return here. Cancel in the browser to leave existing accounts alone.");
                    ui.collapsing("If your administrator blocks sign-in",|ui|{
                        let reason="I need permission to sign in to Synthesis Calendar and read my calendar list, events and sharing settings. I am requesting viewing access only.";
                        ui.label(reason);
                        if ui.button("Copy permission explanation").clicked(){ui.ctx().copy_text(reason.to_owned());}
                    });
                }
                ui.horizontal_wrapped(|ui|{
                    if primary(ui,if self.provider==ICLOUD{"Connect to iCloud"}else{"Continue in browser"},ready){
                        let (args,secret)=self.request();
                        worker.start(ui.ctx(),Job::Connect,"Checking the signed-in account",args,secret);
                    }
                    if ui.button("Clear form").clicked(){
                        self.alias.clear();
                        self.apple.clear();
                        self.password.zeroize();
                    }
                });
            });
        });
        device
    }

    pub fn health(
        &mut self,
        ui: &mut Ui,
        worker: &mut Worker,
        status: &Value,
        model: &Value,
        service: &Value,
    ) {
        card().show(ui,|ui|{
            ui.strong("Check this installation");
            muted(ui,"Read saved reports and verify startup and the offline classifier. This does not run a calendar update.");
            if primary(ui,"Check again",![Job::Status,Job::Model,Job::Service,Job::SetupModel,Job::SetService(true),Job::SetService(false)].iter().any(|job|worker.pending.contains_key(job))){
                self.report_open=false;
                worker.start(ui.ctx(),Job::Status,"Reading reports",words(&["status"]),None);
                worker.start(ui.ctx(),Job::Service,"Reading startup status",words(&["service","status"]),None);
                worker.start(ui.ctx(),Job::Model,"Testing the bundled classifier",words(&["model","status"]),None);
            }
            for account in list(status,"accounts"){
                let id=field(account,"id");
                ui.horizontal_wrapped(|ui|{
                    ui.label(field(account,"name"));
                    if ui.button("Check calendars").clicked(){
                        worker.start(ui.ctx(),Job::Calendars(id.into()),"Checking available calendars",words(&["calendars","--",id]),None);
                    }
                    if matches!(field(account,"provider"),"google"|"outlook") && ui.add_enabled(!worker.pending.contains_key(&Job::Connect),egui::Button::new("Reconnect in browser")).clicked(){
                        worker.start(ui.ctx(),Job::Connect,"Checking the account identity",words(&["reconnect","--",id]),None);
                    }
                });
            }
            if !list(status,"accounts").is_empty(){
                muted(ui,"Check calendar names and access in Accounts. Reconnect verifies the original identity before replacing browser access. If a calendar disappears, check visibility and account permissions before changing any direction.");
            }
        });
        ui.add_space(8.);
        self.background(ui, worker, service);
        ui.add_space(8.);
        self.classifier(ui, worker, model);
        ui.add_space(8.);
        card().show(ui,|ui|{
            ui.strong("Private support report");
            muted(ui,"Only versions, counts, elapsed time and problem categories. Nothing is sent. Copying puts this text on your system clipboard.");
            if ui.button("Preview report").clicked(){
                self.report_open=true;
            }
            if self.report_open {
                let report=support(status,model,service);
                ui.monospace(&report);
                if ui.button("Copy this report").clicked(){ui.ctx().copy_text(report);}
                if ui.button("Close preview").clicked(){self.report_open=false;}
            }
        });
    }

    fn background(&mut self, ui: &mut Ui, worker: &mut Worker, service: &Value) {
        card().show(ui,|ui|{
            ui.strong("Background updates for account routes");
            if calendar_sync_providers::STORE_EDITION {
                muted(ui,"Open Calendar at login and check enabled directions every five minutes while the app is running. Quitting Calendar stops these checks.");
                if service["requires_approval"]==true {ui.label("Allow Calendar in System Settings → General → Login Items.");}
            } else {
                muted(ui,"Closing the app leaves startup enabled. Signing out, sleep or losing the network can delay new protection. Other scheduled workers have separate controls.");
            }
            if service["matches_installation"]==false{
                ui.label("Another installation or profile owns startup. Use that installation to manage it. No second job will start.");
                return;
            }
            let Some(active)=service["registered"].as_bool() else{
                muted(ui,"Startup status unavailable. Check again before changing it.");
                return;
            };
            let installed=service["installed"]==true;
            ui.label(if active{"Registered. Check the last successful report for each direction before relying on protection."}else if installed{"Startup needs repair. Check background permissions for this app."}else{"Startup is off."});
            let pending=worker.pending.contains_key(&Job::SetService(true)) || worker.pending.contains_key(&Job::SetService(false));
            ui.horizontal_wrapped(|ui|{
                if !active && service["requires_approval"]!=true && primary(ui,if installed{"Repair startup"}else{"Start at sign-in"},!pending){self.service_confirmation=Some(true);}
                if installed && ui.add_enabled(!pending,egui::Button::new("Remove background startup")).clicked(){self.service_confirmation=Some(false);}
            });
            if let Some(install)=self.service_confirmation{
                ui.label(if install && calendar_sync_providers::STORE_EDITION {"Calendar will open at login. While open, it can update busy blocks for directions you already enabled."} else if install{"This starts a background check now and at sign-in. Enabled directions may write to calendars."}else{"This stops the account background job and removes its registration. Existing blocks, credentials, decisions and routes remain."});
                ui.horizontal_wrapped(|ui|{
                    if primary(ui,if install{"Confirm startup"}else{"Confirm removal"},!pending && if install{!active}else{installed}){
                        worker.start(ui.ctx(),Job::SetService(install),"Updating background startup",words(&["service",if install{"install"}else{"uninstall"}]),None);
                        self.service_confirmation=None;
                    }
                    if ui.button("Cancel").clicked(){self.service_confirmation=None;}
                });
            }
            ui.collapsing("Before removing the app",|ui|{
                ui.label("Pause or hand off active directions. Remove background startup before uninstalling. Check the next scheduled report on any remaining computer. To forget credentials, disconnect accounts separately after removing their routes. Uninstalling leaves calendar entries and the local profile intact.");
            });
        });
    }

    pub fn pause_download(&mut self) {
        self.downloading = false;
    }
    pub fn received(
        &mut self,
        ctx: &egui::Context,
        worker: &mut Worker,
        model: &mut Value,
        pack: Value,
    ) {
        if !model.is_object() {
            *model = json!({});
        }
        let complete = pack["installed"] == true;
        model["pack"] = pack;
        if self.downloading {
            if complete {
                self.downloading = false;
                worker.start(
                    ctx,
                    Job::SetupModel,
                    "Verifying the model and trying an example",
                    words(&["model", "setup", "--model", "smollm2-135m"]),
                    None,
                );
            } else {
                worker.start(
                    ctx,
                    Job::ModelTransfer,
                    "Downloading offline suggestions",
                    words(&["model", "fetch"]),
                    None,
                );
            }
        }
    }
    fn offline_pack(&mut self, ui: &mut Ui, worker: &mut Worker, model: &Value) {
        let pack = &model["pack"];
        let Some(bytes) = pack["bytes"].as_u64().filter(|n| *n > 0) else {
            return;
        };
        let have = pack["received"].as_u64().unwrap_or_default();
        let ready = pack["packaged"] == true || pack["installed"] == true;
        let current = field(model, "model") == "smollm2-135m";
        let busy = worker.pending.contains_key(&Job::ModelTransfer);
        ui.separator();
        ui.strong("SmolLM2 · 135M · offline language model");
        if pack["recommended"] == true {
            ui.label("Recommended for this computer. Try an example before switching.");
        } else {
            ui.label("We recommend Calendar Lite here. SmolLM2 works best with at least 4 GB of memory, two processors and enough free storage.");
        }
        muted(
            ui,
            "Apache-2.0 · runs on this computer. The model sees a title only. For a smaller memory footprint choose Calendar Lite.",
        );
        if pack["manifest"] != true {
            ui.colored_label(
                egui::Color32::DARK_RED,
                "The model manifest did not verify. Reinstall the signed application.",
            );
            return;
        }
        if ready {
            muted(
                ui,
                if pack["packaged"] == true {
                    "Included with the app · no download needed."
                } else {
                    "Downloaded on this computer. Activation checks the signature, contents and an invented example."
                },
            );
            if ui
                .add_enabled(
                    !busy,
                    egui::Button::new(if current {
                        "Verify installed model"
                    } else {
                        "Test and use SmolLM2"
                    }),
                )
                .clicked()
            {
                worker.start(
                    ui.ctx(),
                    Job::SetupModel,
                    "Checking offline suggestions",
                    words(&["model", "setup", "--model", "smollm2-135m"]),
                    None,
                );
            }
        } else {
            let needed = bytes.saturating_sub(have).saturating_add(1_048_576);
            let space = pack["free"].as_u64();
            let room = space.is_some_and(|n| n >= needed);
            muted(
                ui,
                format!(
                    "{} MB from Hugging Face · {} MB free space required. The existing model stays active until verification succeeds.",
                    bytes.div_ceil(1_000_000),
                    needed.div_ceil(1_000_000)
                ),
            );
            if have > 0 || busy {
                ui.add(
                    egui::ProgressBar::new(have as f32 / bytes as f32)
                        .show_percentage()
                        .text(format!(
                            "{} of {} MB",
                            have / 1_000_000,
                            bytes.div_ceil(1_000_000)
                        )),
                );
            }
            if self.downloading {
                if ui.button("Pause download").clicked() {
                    self.downloading = false;
                }
            } else if !room {
                ui.label(if space.is_none() {
                    "Unable to check disk space. Check storage access."
                } else {
                    "Free more space or use Calendar Lite."
                });
            } else if ui
                .add_enabled(
                    !busy,
                    egui::Button::new(if have > 0 {
                        "Resume and test"
                    } else {
                        "Download, test and use"
                    }),
                )
                .clicked()
            {
                self.downloading = true;
                worker.start(
                    ui.ctx(),
                    Job::ModelTransfer,
                    "Downloading offline suggestions",
                    words(&["model", "fetch"]),
                    None,
                );
            }
        }
        if have > 0 && !busy && !self.downloading {
            if current {
                muted(
                    ui,
                    "To clear the downloaded files, first switch to Calendar Lite.",
                );
            } else if self.clear_model {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Confirm file removal").clicked() {
                        self.clear_model = false;
                        worker.start(
                            ui.ctx(),
                            Job::ModelTransfer,
                            "Clearing model files",
                            words(&["model", "clear-download"]),
                            None,
                        );
                    }
                    if ui.button("Keep files").clicked() {
                        self.clear_model = false;
                    }
                });
            } else if ui.button("Clear downloaded model files…").clicked() {
                self.clear_model = true;
            }
        }
    }

    fn classifier(&mut self, ui: &mut Ui, worker: &mut Worker, model: &Value) {
        card().show(ui, |ui| {
            ui.strong("Offline suggestions");
            muted(ui, "Only titles are classified. Uncertain titles stay Busy. No suggestion grants calendar access or changes who may see a title.");
            if model.is_null() {
                muted(ui, if worker.pending.contains_key(&Job::Model) {
                    "Checking the local model…"
                } else {
                    "Model status unavailable. Check again before changing suggestions."
                });
                return;
            }
            let state = field(model, "state");
            let language = model["selected"] == true;
            let available = model["available"] == true;
            if language {
                let selected = match field(model,"model") {
                    "automatic" => "Automatic · Apple on device when available, otherwise Calendar Lite",
                    "apple-on-device" => "Apple on-device language model",
                    "smollm2-135m" => "SmolLM2 · 135M",
                    "gemma4:12b" => "Gemma 4 12B",
                    "gemma4:e4b" => "Gemma 4 E4B",
                    "qwen2.5:1.5b" => "Qwen 2.5 1.5B",
                    "gpt-oss:20b" => "OpenAI gpt-oss 20B · local",
                    "gpt-oss:120b" => "OpenAI gpt-oss 120B · local",
                    _ => "Unknown model",
                };
                ui.label(format!("Selected · {selected}"));
            } else {
                muted(ui, "Calendar Lite · free · Apache-2.0 · included with the app · no download. Compares words with short examples. Works best for explicit labels like Focus time.");
                if let Some(size) = model["bytes"].as_u64() {
                    ui.label(format!("Local copy · {size} bytes required"));
                }
            }
            ui.label(match state {
                "paused" => "Paused · Busy only",
                "removed" => "Local copy removed · Busy only",
                _ if field(model, "model") == "automatic" && available => "Calendar Lite fallback verified · no download needed",
                "selected" if model["example_passed"] == true => "Local example passed",
                "selected" => "Saved choice · no language model runs during a health check",
                _ if available => "Signature verified · local example passed",
                _ => "Model unavailable · calendar access is separate",
            });
            if worker.pending.contains_key(&Job::SetupModel) || worker.pending.contains_key(&Job::Model) {
                ui.spinner();
                muted(ui, "Checking model and example…");
                return;
            }
            let run = |worker: &mut Worker, ui: &Ui, args: &[&str]| {
                worker.start(ui.ctx(), Job::SetupModel, "Updating offline suggestions", words(args), None);
            };
            ui.horizontal_wrapped(|ui| {
                if (available || state == "selected") && ui.button("Pause suggestions").clicked() {
                    run(worker,ui,&["model","pause"]);
                }
                if state == "paused" && ui.button("Resume suggestions").clicked() {
                    run(worker,ui,&["model","resume"]);
                }
                let label = if language { "Use Calendar Lite" } else if state == "removed" { "Install offline model" } else { "Repair model" };
                if (language || !available && state != "paused") && ui.button(label).clicked() {
                    run(worker,ui,&["model","setup","--model","calendar-lite"]);
                }
                #[cfg(target_os="macos")]
                if field(model,"model") != "automatic" && ui.button("Use Automatic").clicked() {
                    run(worker,ui,&["model","setup","--model","automatic"]);
                }
                if state != "removed" && ui.button("Remove model…").clicked() {
                    self.confirm_remove = true;
                }
            });
            if self.confirm_remove {
                muted(ui, "Removes the selection and profile copy. Suggestions stop. The bundled installer and any system or third-party models stay on this device. Existing blocks and permissions remain.");
                if ui.button("Remove and disable").clicked() {
                    self.confirm_remove = false;
                    run(worker,ui,&["model","remove"]);
                }
                if ui.button("Keep model").clicked() {
                    self.confirm_remove = false;
                }
            }
            self.offline_pack(ui,worker,model);
            #[cfg(target_os="macos")]
            ui.collapsing("Apple on-device language model", |ui| {
                muted(ui, "Requires a supported Mac with Apple Intelligence already available. Apple manages the model. The app checks an invented example before switching. If unavailable, the current setting stays in place.");
                if ui.button("Test and use Apple on-device model").clicked() {
                    run(worker,ui,&["model","setup","--model","apple-on-device"]);
                }
            });
            ui.collapsing("Use an existing local Ollama model", |ui| {
                muted(ui, "Optional. Select only a trusted local installation. It receives titles and, for requested copy reviews, comparison evidence over the local loopback connection. No model is downloaded. A failed example keeps the current choice.");
                for (name,flag) in [
                    ("Test and use OpenAI gpt-oss 20B","installed:gpt-oss:20b"),
                    ("Test and use OpenAI gpt-oss 120B","installed:gpt-oss:120b"),
                    ("Test and use Qwen 2.5 1.5B","installed:qwen2.5:1.5b"),
                    ("Test and use Gemma 4 E4B","installed:gemma4:e4b"),
                    ("Test and use Gemma 4 12B","installed:gemma4:12b"),
                ] {
                    if ui.button(name).clicked() {
                        run(worker,ui,&["model","setup","--model",flag]);
                    }
                }
            });
        });
    }
}

// Positive allowlist. Never copy arbitrary fields, identifiers, error strings,
// timestamps, calendar names or provider responses from a diagnostic record.
fn support(status: &Value, model: &Value, service: &Value) -> String {
    let mut text = format!("Synthesis Calendar {}\n", env!("CARGO_PKG_VERSION"));
    for key in ["accounts", "routes", "local_workers"] {
        let count = status[key]
            .as_array()
            .map_or_else(|| "unknown".into(), |v| v.len().to_string());
        text.push_str(&format!("{key}  {count}\n"));
    }
    let routes = list(status, "routes");
    for category in [
        "blocked",
        "pending_readback",
        "audience_changed",
        "generic_fallback",
        "never_synced",
    ] {
        let n = routes
            .iter()
            .filter(|r| r["health"]["state"] == category)
            .count();
        if n > 0 {
            text.push_str(&format!("{category}  {n}\n"));
        }
    }
    for key in [
        "access",
        "blocked",
        "stale",
        "failed",
        "review",
        "unavailable",
    ] {
        let n = list(status, "local_workers")
            .iter()
            .filter(|r| r["state"] == key)
            .count();
        if n > 0 {
            text.push_str(&format!("worker {key}  {n}\n"));
        }
    }
    let flag = |v: &Value| match v.as_bool() {
        Some(true) => "yes",
        Some(false) => "no",
        None => "unknown",
    };
    text.push_str(&format!(
        "startup registered  {}\nmodel available  {}",
        flag(&service["registered"]),
        flag(&model["available"])
    ));
    if let Some(n) = model["elapsed_ms"].as_u64().filter(|n| *n < 60000) {
        text.push_str(&format!("\nmodel check  {n} ms"));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn preview_never_copies_provider_text_or_identifiers() {
        let status = json!({"accounts":[{"name":"Private"}],"routes":[{"health":{"state":"blocked","message":"Private","at":"Private"}}],"local_workers":[{"name":"Private","state":"Private"}]});
        let report = support(
            &status,
            &json!({"model":"Private","elapsed_ms":44}),
            &json!({"path":"Private"}),
        );
        assert!(!report.contains("Private"));
        assert!(report.contains("blocked  1") && report.contains("44 ms"));
        assert!(support(&Value::Null, &Value::Null, &Value::Null).contains("unknown"));
    }
    #[test]
    fn open_support_preview_does_not_repeat_old_diagnostic_success() {
        let mut screen = crate::test_ui::Screen::new();
        let mut setup = Setup::default();
        let status = json!({"routes":[], "accounts":[], "local_workers":[]});
        let model = json!({"available":true, "state":"bundled"});
        let service = json!({"registered":true, "installed":true});
        for click in [None, Some("Preview report")] {
            screen.frame(click, |ui, w| {
                setup.health(ui, w, &status, &model, &service)
            });
        }
        assert!(screen.has("startup registered  yes") && screen.has("model available  yes"));
        screen.frame(None, |ui, w| {
            setup.health(ui, w, &status, &Value::Null, &Value::Null)
        });
        assert!(
            screen.has("startup registered  unknown") && screen.has("model available  unknown")
        );
        assert!(!screen.has("Repair model") && !screen.has("Pause suggestions"));
        assert!(screen.worker.last_args.is_none());
    }

    #[test]
    fn sign_in_only_accepts_a_local_alias_and_icloud_password_is_piped() {
        let mut form = Setup {
            provider: GOOGLE,
            alias: "Work".into(),
            ..Default::default()
        };
        let (args, private) = form.request();
        assert_eq!(args, words(&["connect", "google", "--name=Work"]));
        assert!(private.is_none());
        form.provider = ICLOUD;
        form.password = Zeroizing::new("test-apple-password".into());
        let (args, private) = form.request();
        assert!(private.is_some() && form.password.is_empty());
        assert!(args.iter().all(|s| !s.contains("test-apple-password")));
        assert!(!form.valid_alias(&json!({"accounts":[{"id":"Work"}]})));
    }
    #[test]
    fn welcome_and_support_controls_dispatch_only_requested_actions() {
        let mut screen = crate::test_ui::Screen::new();
        let mut form = Setup::default();
        let status = json!({"accounts":[],"routes":[]});
        for click in [None, Some("Try a sample")] {
            let mut sample = false;
            screen.frame(click, |ui, w| sample = form.welcome(ui, w, &status));
            assert_eq!(sample, click.is_some());
            assert!(screen.worker.last_args.is_none());
            assert!(!screen.has("client secret"));
        }
        let model = json!({"available":true,"state":"bundled"});
        let service = json!({"registered":false,"installed":false,"matches_installation":true});
        for click in [
            None,
            Some("Start at sign-in"),
            Some("Cancel"),
            Some("Pause suggestions"),
        ] {
            screen.frame(click, |ui, w| form.health(ui, w, &status, &model, &service));
            if click != Some("Pause suggestions") {
                assert!(screen.worker.last_args.is_none());
            }
        }
        assert_eq!(screen.worker.last_args, Some(words(&["model", "pause"])));
    }
}
