use crate::client::{Job, Worker, words};
use crate::view::{card, input, muted, primary};
use eframe::egui::{self, Context, RichText, Ui};
use serde_json::Value;
use zeroize::{Zeroize, Zeroizing};

#[cfg(test)]
mod tests;

/// Private input travels directly to the command's stdin. Only the static label is shown in progress.
pub struct Request {
    pub job: Job,
    label: &'static str,
    pub args: Vec<String>,
    private_input: Option<Zeroizing<String>>,
}

impl Request {
    fn new(job: Job, label: &'static str, args: &[&str]) -> Self {
        Self {
            job,
            label,
            args: words(args),
            private_input: None,
        }
    }

    pub fn start(self, ctx: &Context, worker: &mut Worker) {
        worker.start(ctx, self.job, self.label, self.args, self.private_input);
    }
}

#[derive(Default, PartialEq)]
enum Transport {
    #[default]
    Google,
    Ssh,
    Local,
}

#[derive(Default)]
enum PairCode {
    #[default]
    Hidden,
    Requested,
    Visible(Zeroizing<String>),
    Failed,
}

impl PairCode {
    fn receive(&mut self, result: Result<Value, String>) {
        let code = result
            .ok()
            .and_then(|mut reply| match reply.get_mut("pairing_code") {
                Some(Value::String(code)) if !code.is_empty() => {
                    Some(Zeroizing::new(std::mem::take(code)))
                }
                _ => None,
            });
        // Navigation or clicking Hide while the command was running cancels a reveal.
        if matches!(self, Self::Requested) {
            *self = code.map_or(Self::Failed, Self::Visible);
        }
    }

    fn ui(&mut self, ui: &mut Ui, pending: bool) -> Option<Request> {
        ui.strong("Pair another computer");
        muted(
            ui,
            "Sign in to the same Google account on the other computer and choose Join. Transfer this code privately. It contains the document’s decryption key.",
        );
        match self {
            Self::Visible(code) => {
                ui.add(egui::Label::new(RichText::new(code.as_str()).monospace()).wrap());
                let mut hide = false;
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Copy pairing code").clicked() {
                        ui.ctx().copy_text(code.to_string());
                    }
                    hide = ui.button("Hide pairing code").clicked();
                });
                if hide {
                    *self = Self::Hidden;
                }
            }
            Self::Requested => {
                if ui.button("Cancel reveal").clicked() {
                    *self = Self::Hidden;
                }
            }
            Self::Hidden | Self::Failed => {
                if matches!(self, Self::Failed) {
                    ui.label(
                        "The code could not be read. Check the Google connection and try again.",
                    );
                }
                if ui
                    .add_enabled(!pending, egui::Button::new("Reveal pairing code"))
                    .clicked()
                {
                    *self = Self::Requested;
                    return Some(Request::new(
                        Job::DevicePairCode,
                        "Reading this computer’s pairing code",
                        &["coordination", "google-pair-code"],
                    ));
                }
            }
        }
        None
    }
}

#[derive(Default)]
pub struct DeviceSetup {
    transport: Transport,
    join: bool,
    name: String,
    ssh_host: String,
    local_folder: String,
    client_id: String,
    client_secret: Zeroizing<String>,
    incoming_code: Zeroizing<String>,
    pair_code: PairCode,
}

impl DeviceSetup {
    pub fn clear_private_fields(&mut self) {
        self.client_id.clear();
        self.client_secret.zeroize();
        self.incoming_code.zeroize();
        self.pair_code = PairCode::Hidden;
    }

    pub fn accept_pair_code(&mut self, result: Result<Value, String>) {
        self.pair_code.receive(result);
    }

    pub fn reconnect(
        &mut self,
        ui: &mut Ui,
        saved: Option<&Value>,
        changing: bool,
    ) -> Option<Request> {
        self.pair_code = PairCode::Hidden;
        if !saved.is_some_and(|v| v["attached"] == true && v["transport"] == "google") {
            self.clear_private_fields();
            return None;
        }
        self.reconnect_form(ui, changing)
    }

    fn reconnect_form(&mut self, ui: &mut Ui, changing: bool) -> Option<Request> {
        card()
            .show(ui, |ui| {
                ui.strong("Google sign-in");
                muted(ui, "Sign in again with the Google account that owns this device group. Calendar Sync uses the saved application registration.");
                ui.add_enabled_ui(!changing, |ui| self.authorization(ui, "Reconnect Google")).inner
            })
            .inner
    }

    pub fn ui(
        &mut self,
        ui: &mut Ui,
        state: &Value,
        changing: bool,
        fetching_code: bool,
    ) -> Option<Request> {
        if state["attached"] == true {
            if state["transport"] == "google" {
                let mut request = None;
                if state["can_pair"] == true {
                    request = card()
                        .show(ui, |ui| self.pair_code.ui(ui, fetching_code))
                        .inner;
                } else {
                    self.pair_code = PairCode::Hidden;
                }
                return self.reconnect_form(ui, changing).or(request);
            }
            self.clear_private_fields();
            return None;
        }
        self.pair_code = PairCode::Hidden;
        if state["attached"] != false || !state["error"].is_null() {
            muted(ui, "Checking how this computer is connected…");
            return None;
        }
        card()
            .show(ui, |ui| {
                ui.strong("Connect this computer");
                let changed = ui
                    .horizontal_wrapped(|ui| {
                        let google = ui.radio_value(
                            &mut self.transport,
                            Transport::Google,
                            "Google account",
                        );
                        let ssh = ui.radio_value(&mut self.transport, Transport::Ssh, "SSH host");
                        let local = ui.radio_value(
                            &mut self.transport,
                            Transport::Local,
                            "Single computer / local folder",
                        );
                        google.changed() || ssh.changed() || local.changed()
                    })
                    .inner;
                if changed {
                    self.clear_private_fields();
                }
                ui.add_enabled_ui(!changing, |ui| match self.transport {
                    Transport::Google => self.google_ui(ui, state["google_signed_in"] == true),
                    Transport::Ssh | Transport::Local => self.address_ui(ui),
                })
                .inner
            })
            .inner
    }

    fn google_ui(&mut self, ui: &mut Ui, signed_in: bool) -> Option<Request> {
        muted(
            ui,
            "A private Google Doc holds your computers’ encrypted sync state. Google sign-in here grants access to that document. Calendar access requires separate consent in Accounts.",
        );
        if ui
            .horizontal_wrapped(|ui| {
                let home = ui.radio_value(&mut self.join, false, "Create on first computer");
                let travel = ui.radio_value(&mut self.join, true, "Join on another computer");
                home.changed() || travel.changed()
            })
            .inner
        {
            self.incoming_code.zeroize();
        }
        if !signed_in {
            muted(
                ui,
                if self.join {
                    "Sign in with the Google account used on your first computer, then enter its pairing code."
                } else {
                    "Sign in on your home computer, then create the private document and pair your other computers."
                },
            );
            return self.authorization(ui, "Sign in with Google");
        }

        input(
            ui,
            "This computer’s name",
            &mut self.name,
            if self.join { "Travel" } else { "Home" },
            false,
        );
        let name = self.name.trim();
        if self.join {
            input(
                ui,
                "Pairing code from the first computer",
                &mut self.incoming_code,
                "Paste the private code here",
                true,
            );
            if primary(
                ui,
                "Join with pairing code",
                !name.is_empty() && !self.incoming_code.trim().is_empty(),
            ) {
                let mut request = Request::new(
                    Job::DeviceChange,
                    "Pairing this computer with the private document",
                    &["coordination", "google-join", "--device", name],
                );
                request.private_input = Some(std::mem::take(&mut self.incoming_code));
                return Some(request);
            }
        } else {
            muted(
                ui,
                "Create one document for these computers. A computer joining an existing group needs its pairing code.",
            );
            if primary(ui, "Create private Google Doc", !name.is_empty()) {
                return Some(Request::new(
                    Job::DeviceChange,
                    "Creating the private coordination document",
                    &["coordination", "google-create", "--device", name],
                ));
            }
        }
        None
    }

    fn authorization(&mut self, ui: &mut Ui, button: &str) -> Option<Request> {
        ui.collapsing(
            "Use an organization’s Google application registration",
            |ui| {
                input(
                    ui,
                    "Desktop application client ID",
                    &mut self.client_id,
                    "Google desktop OAuth client ID",
                    false,
                );
                input(
                    ui,
                    "Desktop client secret",
                    &mut self.client_secret,
                    "If required by this registration",
                    true,
                );
            },
        );
        if !primary(ui, button, true) {
            return None;
        }
        let mut request = Request::new(
            Job::DeviceGoogleSignIn,
            "Waiting for Google device-coordination consent",
            &["coordination", "google-sign-in"],
        );
        if !self.client_id.trim().is_empty() {
            request
                .args
                .extend(words(&["--client-id", self.client_id.trim()]));
        }
        if !self.client_secret.is_empty() {
            request.args.push("--secret-stdin".into());
            request.private_input = Some(std::mem::take(&mut self.client_secret));
        }
        Some(request)
    }

    fn address_ui(&mut self, ui: &mut Ui) -> Option<Request> {
        let local = self.transport == Transport::Local;
        muted(
            ui,
            if local {
                "A local folder works on one computer. For automatic takeover, use an authority both computers can reach independently."
            } else {
                "Choose a trusted SSH host that stays online when either sync computer sleeps or disconnects."
            },
        );
        input(
            ui,
            "This computer’s name",
            &mut self.name,
            "For example, Home",
            false,
        );
        let address = if local {
            input(
                ui,
                "Authority folder path",
                &mut self.local_folder,
                "Path to your coordination folder",
                false,
            );
            &self.local_folder
        } else {
            input(
                ui,
                "SSH host configured on this computer",
                &mut self.ssh_host,
                "For example, calendar-authority",
                false,
            );
            &self.ssh_host
        };
        if primary(
            ui,
            "Attach as viewer",
            !self.name.trim().is_empty() && !address.trim().is_empty(),
        ) {
            return Some(Request::new(
                Job::DeviceChange,
                "Attaching this computer as a viewer",
                &[
                    "coordination",
                    "attach",
                    "--device",
                    self.name.trim(),
                    if local { "--local" } else { "--ssh" },
                    address.trim(),
                ],
            ));
        }
        None
    }
}
