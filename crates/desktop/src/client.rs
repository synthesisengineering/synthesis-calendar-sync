use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use zeroize::Zeroizing;

#[cfg(all(target_os = "macos", not(feature = "mac-app-store")))]
#[path = "owner_client.rs"]
mod owner_client;

#[derive(Clone)]
pub struct Client {
    binary: PathBuf,
    launch: crate::upgrade::Launch,
    pub data_dir: Option<PathBuf>,
}

impl Client {
    pub fn installed(data_dir: Option<PathBuf>) -> Result<Self, String> {
        let executable = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut binary = executable.clone();
        binary.set_file_name(format!(
            "synthesis-calendar-sync{}",
            std::env::consts::EXE_SUFFIX
        ));
        if !binary.is_file() {
            return Err("The Synthesis Calendar command is missing from this installation. Reinstall the package that contains both applications.".into());
        }
        let launch = crate::upgrade::Launch::record(&executable, &binary)?;
        Ok(Self {
            binary,
            data_dir,
            launch,
        })
    }
    pub fn replaced(&self) -> bool {
        self.launch.changed()
    }

    pub fn execute(
        &self,
        args: Vec<String>,
        secret: Option<Zeroizing<String>>,
    ) -> Result<Value, String> {
        if self.replaced() {
            return Err(crate::upgrade::CHANGED.into());
        }
        #[cfg(all(target_os = "macos", feature = "mac-app-store"))]
        if let [group, action] = args.as_slice()
            && group == "service"
            && secret.is_none()
        {
            return crate::store_runtime::service(action, self.data_dir.is_some());
        }
        if args.first().is_some_and(|a| a == "owner-action")
            && (secret.is_none() || !(args.len() == 1 || args.len() == 2 && args[1] == "--confirm"))
        {
            return Err("Invalid standalone editor request.".into());
        }
        if args.first().is_some_and(|a| a == "owner-event") {
            #[cfg(all(target_os = "macos", not(feature = "mac-app-store")))]
            if args.len() == 1
                && self.data_dir.is_none()
                && let Some(request) = secret
            {
                return owner_client::submit(&self.binary, &request);
            }
            return Err("Open the installed paired Mac calendar to make changes.".into());
        }
        // Never echo external diagnostics from a request that could contain a pairing key.
        let private_failure = match args.as_slice() {
            [action, ..] if action == "device-action" => Some(
                "Check Calendar access, refresh and verify the original event before trying again.",
            ),
            [action] if action == "owner-action" => {
                Some("Could not verify this draft. Check the account and refresh.")
            }
            [action, flag] if action == "owner-action" && flag == "--confirm" => {
                Some("No confirmation. Check the original calendar before acting.")
            }
            [group, action, ..] if group == "coordination" => match action.as_str() {
                "google-join" => Some(
                    "Pairing failed. Check the code and the signed-in Google account, then try again.",
                ),
                "google-pair-code" => Some(
                    "The pairing code could not be read. Check the Google connection and try again.",
                ),
                "google-sign-in" if secret.is_some() => {
                    Some("Google sign-in failed. Check the application registration and try again.")
                }
                _ => None,
            },
            _ => None,
        };
        let mut command = if args.first().is_some_and(|a| a == "device-action") {
            if !cfg!(all(target_os = "macos", feature = "mac-app-store"))
                || self.data_dir.is_some()
                || secret.is_none()
                || !(args.len() == 1 || args.len() == 2 && args[1] == "--confirm")
            {
                return Err("A selected Mac calendar and a verified draft are required.".into());
            }
            Command::new(self.binary.with_file_name("MacCalendarReader"))
        } else {
            let mut cli = Command::new(&self.binary);
            cli.arg("--json");
            if let Some(dir) = &self.data_dir {
                cli.arg("--data-dir").arg(dir);
            }
            cli
        };
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        command
            .args(args)
            .stdin(if secret.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|error| format!("Could not open the Synthesis Calendar command: {error}"))?;
        if let Some(secret) = secret {
            let mut pipe = child
                .stdin
                .take()
                .ok_or("The private input pipe could not be opened.")?;
            pipe.write_all(secret.as_bytes())
                .and_then(|()| pipe.write_all(b"\n"))
                .map_err(|error| {
                    format!("Could not pass private input to Synthesis Calendar: {error}")
                })?;
        }
        let output = child
            .wait_with_output()
            .map_err(|error| error.to_string())?;
        let stdout = Zeroizing::new(output.stdout);
        let stderr = Zeroizing::new(output.stderr);
        if !output.status.success()
            && let Some(message) = private_failure
        {
            return Err(message.into());
        }
        let json = serde_json::from_slice::<Value>(&stdout);
        if !output.status.success() {
            let diagnostic = serde_json::from_slice::<Value>(&stderr).ok();
            let message = json
                .as_ref()
                .ok()
                .or(diagnostic.as_ref())
                .and_then(|v| v.get("error"))
                .and_then(|v| {
                    v.as_str()
                        .or_else(|| v.get("message").and_then(Value::as_str))
                })
                .unwrap_or_default();
            let stderr = String::from_utf8_lossy(&stderr);
            let message = if message.is_empty() {
                stderr.trim()
            } else {
                message
            };
            return Err(if message.is_empty() {
                format!("Synthesis Calendar exited with {}.", output.status)
            } else {
                message.chars().take(1500).collect()
            });
        }
        json.map_err(|_| "The installed command returned an unreadable response. Install matching command and desktop versions.".into())
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Job {
    #[cfg(target_os = "macos")]
    DeviceCalendars,
    Agenda(String),
    Reminders(std::time::Instant),
    Rename,
    OwnerEvent,
    Demo,
    Status,
    Model,
    SetupModel,
    ModelTransfer,
    Service,
    Connect,
    AuthorizeReaders(String),
    AuthorizeWrites(String),
    Calendars(String),
    AddRoute,
    Mesh,
    Preview(String),
    Enable(String),
    Pause(String),
    Sync(String),
    EditEvent(String),
    SetPolicy(String),
    Remove(String),
    RetirementPreview(u64),
    Disconnect(String),
    SetService(bool),
    MigrationReview(u64),
    MigrationCoverage(u64),
    MigrationChange(u64),
    MigrationMode,
    DeviceStatus,
    DeviceProfile,
    DeviceChange,
    DeviceGoogleSignIn,
    DevicePairCode,
    PairedSettings,
    PairedReview(String),
    Projection(String),
}

pub struct Reply {
    pub job: Job,
    pub value: Result<Value, String>,
}

pub struct Worker {
    pub client: Result<Client, String>,
    #[cfg(test)]
    pub last_args: Option<Vec<String>>,
    tx: Sender<Reply>,
    rx: Receiver<Reply>,
    pub pending: BTreeMap<Job, String>,
}

impl Worker {
    pub fn new(data_dir: Option<PathBuf>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            client: Client::installed(data_dir),
            #[cfg(test)]
            last_args: None,
            tx,
            rx,
            pending: BTreeMap::new(),
        }
    }

    pub fn start(
        &mut self,
        ctx: &eframe::egui::Context,
        job: Job,
        label: &str,
        args: Vec<String>,
        secret: Option<Zeroizing<String>>,
    ) {
        if self.pending.contains_key(&job) {
            return;
        }
        #[cfg(test)]
        {
            self.last_args = Some(args.clone());
        }
        self.pending.insert(job.clone(), label.to_string());
        let tx = self.tx.clone();
        let client = self.client.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let value = client.and_then(|c| c.execute(args, secret));
            let _ = tx.send(Reply { job, value });
            ctx.request_repaint();
        });
    }

    pub fn completed(&mut self) -> Vec<Reply> {
        let results: Vec<_> = self.rx.try_iter().collect();
        for reply in &results {
            self.pending.remove(&reply.job);
        }
        results
    }
}

pub fn words(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_owned()).collect()
}

#[derive(Clone, Copy, Default)]
pub enum StartView {
    #[default]
    Calendar,
    Assistant,
    GoogleDemo,
    Migration,
    Coverage,
    CoverageExample,
    Routes,
    Devices,
    Health,
}

pub enum Capture {
    File(PathBuf),
    Sample(crate::agenda::Mode),
}

#[derive(Default)]
pub struct Options {
    pub data_dir: Option<PathBuf>,
    pub screenshot: Option<Capture>,
    pub smoke_test: bool,
    pub view: StartView,
    pub retirement_route: Option<String>,
    pub google: crate::google_demo::GoogleDemo,
}

impl Options {
    pub fn parse(input: impl IntoIterator<Item = OsString>) -> Result<Self, String> {
        let mut options = Self::default();
        let mut args = input.into_iter().peekable();
        if args.peek().is_some_and(|arg| arg == "--capture-sample") {
            use crate::agenda::Mode;
            args.next();
            let layout = match args.next().as_deref().and_then(|s| s.to_str()) {
                Some("day") => Mode::Day,
                Some("week") => Mode::Week,
                Some("month") => Mode::Month,
                Some("agenda") => Mode::Agenda,
                _ => return Err("Choose day, week, month or agenda for the sample.".into()),
            };
            if args.next().is_some() {
                return Err("The sample capture takes only a calendar layout.".into());
            }
            return Ok(Self {
                smoke_test: true,
                screenshot: Some(Capture::Sample(layout)),
                ..Default::default()
            });
        }
        let mut view_selected = false;
        while let Some(arg) = args.next() {
            if matches!(arg.to_str(), Some("--view" | "--preview-retirement")) {
                if view_selected {
                    return Err("Choose one initial desktop view.".into());
                }
                view_selected = true;
            }
            match arg.to_str() {
                Some("--preview-retirement") => {
                    let route = args.next().and_then(|value| value.into_string().ok()).filter(|id| !id.trim().is_empty() && !id.starts_with('-')).ok_or("--preview-retirement requires a configured route ID")?;
                    options.view = StartView::Routes;
                    options.retirement_route = Some(route);
                }
                Some("--data-dir") => options.data_dir = Some(args.next().ok_or("--data-dir needs a directory")?.into()),
                Some("--screenshot") => options.screenshot = Some(Capture::File(args.next().ok_or("--screenshot needs a PNG path")?.into())),
                Some("--smoke-test") => options.smoke_test = true,
                Some("--google-audience") => options.google.audience = args.next().and_then(|v| v.into_string().ok()).ok_or("Missing demo audience")?,
                Some("--google-view") => options.google.view = args.next().and_then(|v| v.into_string().ok()).ok_or("Missing demo view")?,
                Some("--view") => match args.next().and_then(|arg| arg.into_string().ok()).as_deref() {
                    Some("calendar") => options.view = StartView::Calendar,
                    Some("assistant") => options.view = StartView::Assistant,
                    Some("google-demo") => options.view = StartView::GoogleDemo,
                    Some("migration") => options.view = StartView::Migration,
                    Some("coverage") => options.view = StartView::Coverage,
                    Some("coverage-example") => options.view = StartView::CoverageExample,
                    Some("devices") => options.view = StartView::Devices,
                    Some("health") => options.view = StartView::Health,
                    _ => return Err("--view accepts calendar, assistant, google-demo, migration, coverage, coverage-example, devices or health".into()),
                },
                _ => return Err("Usage: synthesis-calendar-sync-desktop [--data-dir PATH] [--view calendar|assistant|google-demo|migration|coverage|coverage-example|devices|health | --preview-retirement ROUTE] [--smoke-test] [--screenshot PNG]".into()),
            }
        }
        options
            .google
            .validate(matches!(options.view, StartView::GoogleDemo))?;
        Ok(options)
    }
}

#[cfg(test)]
mod sample_tests {
    use super::*;

    #[test]
    fn capture_cannot_take_a_live_profile_or_another_view() {
        let parse = |args: &[&str]| Options::parse(args.iter().map(OsString::from));
        for layout in ["day", "week", "month", "agenda"] {
            let opt = parse(&["--capture-sample", layout]).unwrap();
            assert!(opt.smoke_test && opt.data_dir.is_none());
            assert!(matches!(opt.screenshot, Some(Capture::Sample(_))));
        }
        for invalid in [
            &["--capture-sample", "contacts"][..],
            &["--capture-sample", "day", "--data-dir", "live"],
            &["--view", "health", "--capture-sample", "day"],
            &["--capture-sample", "week", "--screenshot", "test.png"],
        ] {
            assert!(parse(invalid).is_err());
        }
        assert!(parse(&[]).unwrap().screenshot.is_none());
    }
}
