mod agenda;
mod coordination;
mod engine;
#[cfg(any(test, target_os = "macos"))]
mod local_workers;
#[cfg(target_os = "macos")]
mod mac;
mod migration;
mod my_agenda;
mod owner;
#[cfg(any(test, target_os = "macos"))]
mod paired_health;
#[cfg(target_os = "macos")]
mod paired_settings;
#[cfg(any(test, target_os = "macos"))]
mod paired_snapshot;
mod pilot;
mod portable;
mod review;
mod service;
mod store;

use anyhow::{Context, Result, ensure};
use calendar_sync_core::{Category, Endpoint, Policy, Route, sample::demo};
use calendar_sync_providers::{Account, BUILD_MODE, BuildMode, Provider, ProviderKind};
use clap::{Args, Parser, Subcommand, ValueEnum};
pub(crate) use portable::{import_config, portable_config};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{self, Read},
    path::PathBuf,
    time::Duration,
};
use store::Store;

#[derive(Parser)]
#[command(
    name = "synthesis-calendar-sync",
    version,
    about = "Synthesis Calendar. See your availability on every calendar. Start with 'demo'."
)]
struct Cli {
    #[arg(long, global = true)]
    json: bool,
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Review and change the two-Mac worker's calendars and private directions.
    #[cfg(target_os = "macos")]
    PairedSettings {
        /// Read a JSON object from standard input for changes. Use show for the current choices.
        #[arg(value_parser=["show","preview","approve","cancel","sign-in","review","classify","agenda","pause-writes","preview-batch","approve-batch"])]
        action: String,
    },
    /// Read selected calendars already on this Mac without adding accounts or routes.
    #[cfg(target_os = "macos")]
    Mac {
        #[command(subcommand)]
        action: mac::Action,
    },
    /// Finish a retired two-computer calendar pilot on this computer.
    Pilot {
        #[command(subcommand)]
        action: pilot::Command,
    },
    /// Manage the sync computer, authorized standbys and the independent ownership service.
    Coordination {
        #[command(subcommand)]
        command: coordination::Command,
    },
    /// Observe existing calendar blocks and review or undo suggested relationships locally.
    Migration {
        #[command(subcommand)]
        action: migration::Command,
    },
    /// Filtered read-only My Agenda action or isolated local calendar export. Disabled by default.
    MyAgenda(my_agenda::Options),
    /// Owner's calendar with verified availability copies grouped under their originals.
    Agenda {
        #[arg(long)]
        from: Option<chrono::NaiveDate>,
        #[arg(long,default_value_t=7,value_parser=clap::value_parser!(u64).range(1..=93))]
        days: u64,
        #[arg(long)]
        sample: bool,
        /// Show the five invented commitments and their shared coverage.
        #[arg(long, conflicts_with = "sample")]
        story: bool,
        #[arg(long, hide=true, conflicts_with_all=["sample","story"])]
        track_changes: bool,
    },
    /// Record the owner's decision for one verified ambiguous occurrence.
    Resolve,
    /// Review one standalone calendar action on stdin and commit only its exact preview.
    OwnerAction {
        #[arg(long)]
        confirm: bool,
    },
    /// Rename one writable original. Supply the new title on standard input.
    EditTitle {
        #[arg(long)]
        calendar: String,
        #[arg(long)]
        event: String,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        confirm: bool,
    },
    /// Explore invented calendars without connecting accounts.
    Demo {
        #[arg(long, default_value = "normal")]
        scenario: String,
        #[arg(long)]
        fresh: bool,
        /// Simulated approval for the owner and scheduler. Never changes real access.
        #[arg(long, value_parser=["unapproved","incomplete","approved","withdrawn"])]
        google_audience: Option<String>,
        /// Inspect the invented destination or a specific reader's view.
        #[arg(long, value_parser=["calendar","titles","free-busy"])]
        google_view: Option<String>,
    },
    /// Show the local model status.
    Model {
        #[command(subcommand)]
        command: ModelCommand,
    },
    /// Show connected accounts, routes and last synchronization.
    Status,
    Accounts,
    /// Renew access for the same verified calendar owner.
    Reconnect {
        account: String,
    },
    /// Connect a Google, Outlook or iCloud account and store credentials in the OS vault.
    Connect {
        #[arg(value_enum)]
        provider: Kind,
        #[arg(long)]
        name: String,
        #[arg(long)]
        client_id: Option<String>,
        #[arg(long)]
        username: Option<String>,
        #[arg(long)]
        secret_stdin: bool,
        /// Microsoft work/school only. Request permission to verify individually named title readers.
        #[arg(long)]
        verify_readers: bool,
    },
    /// Authorize named-reader verification on an existing Microsoft work/school account.
    AuthorizeReaders {
        account: String,
    },
    /// Request event write access for a previously read-only Google or Microsoft account.
    AuthorizeWrites {
        account: String,
    },
    /// Remove stored credentials after removing this account's routes.
    Disconnect {
        account: String,
    },
    Calendars {
        account: String,
    },
    Route {
        #[command(subcommand)]
        command: Routes,
    },
    /// Read a complete calendar window and show proposed changes.
    Preview {
        route: Option<String>,
        #[arg(long, value_enum)]
        viewer: Option<Viewer>,
    },
    /// Approve this exact route and title audience after preview.
    Enable {
        route: String,
        #[arg(long)]
        approval: String,
    },
    /// Pause future writes on this route.
    Pause {
        route: String,
    },
    /// Synchronize enabled routes and persist individual write receipts.
    Sync {
        route: Option<String>,
    },
    /// Run catch-up sync repeatedly. Stopping the process stops this watch.
    Watch {
        #[arg(long,default_value_t=300,value_parser=clap::value_parser!(u64).range(15..=86400))]
        interval: u64,
    },
    /// Manage background synchronization in your OS login session.
    Service {
        #[command(subcommand)]
        command: service::ServiceCommand,
    },
}
#[derive(Subcommand)]
enum ModelCommand {
    Status,
    /// Obtain one verified segment. Partial downloads never activate automatically.
    Fetch,
    /// Remove downloaded model files. Calendar records are never removed.
    ClearDownload,
    #[command(hide = true)]
    LocalInference,
    #[command(hide = true)]
    Infer,
    #[command(hide = true)]
    ExternalInference,
    Pause,
    Resume,
    Remove,
    /// Choose local suggestions. On macOS, Automatic uses Apple when available.
    Setup {
        #[arg(long, default_value = if cfg!(target_os = "macos") { "automatic" } else { "calendar-lite" })]
        model: String,
    },
}
#[derive(Clone, Copy, ValueEnum)]
enum Kind {
    Google,
    Outlook,
    Icloud,
}
#[derive(Clone, Copy, ValueEnum)]
enum Viewer {
    Titles,
    Availability,
}
#[derive(Clone, Copy, ValueEnum)]
enum PolicyName {
    Busy,
    Guidance,
}
#[derive(Args)]
struct Rules {
    #[arg(long, value_enum, default_value = "busy")]
    policy: PolicyName,
    #[arg(long)]
    reason_reader: Vec<String>,
    #[arg(long)]
    guidance_reader: Vec<String>,
    #[arg(long)]
    book_over_focus: bool,
}
impl Rules {
    fn make(self) -> Policy {
        fn names(v: Vec<String>) -> BTreeSet<String> {
            v.into_iter()
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        }
        Policy {
            guidance: matches!(self.policy, PolicyName::Guidance),
            reason_readers: names(self.reason_reader),
            guidance_readers: names(self.guidance_reader),
            book_over_focus: self.book_over_focus,
        }
    }
}
#[derive(Subcommand)]
enum Routes {
    List,
    Add {
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: String,
        #[command(flatten)]
        rules: Rules,
    },
    /// Plan both directions between every selected calendar. New routes start paused and Busy-only.
    Mesh {
        #[arg(long = "calendar", required = true)]
        calendars: Vec<String>,
    },
    /// Change display policy. Preview and approve the new audience before resuming rich titles.
    Policy {
        route: String,
        #[command(flatten)]
        rules: Rules,
    },
    /// Set an owner correction for a source reference in the preview; use 'clear' to remove it.
    Override {
        route: String,
        source_ref: String,
        category: String,
        /// Bind this correction to the current occurrence from the owner preview.
        #[arg(long)]
        revision: Option<String>,
    },
    /// Exclude a legacy block by its preview reference, or restore it with --undo.
    Exclude {
        route: String,
        source_ref: String,
        #[arg(long)]
        undo: bool,
    },
    /// Preview or remove this direction's owned blocks before disconnecting an account.
    Remove {
        route: String,
        /// List owned blocks using provider and journal reads.
        #[arg(long, conflicts_with = "confirm")]
        dry_run: bool,
        /// Retire the owned blocks but retain the paused direction and its local baseline for rollback.
        #[arg(long, requires = "confirm")]
        keep_route: bool,
        #[arg(long)]
        confirm: bool,
    },
}

fn account_value(a: &Account) -> Value {
    json!({"id":a.id,"name":a.id,"provider":a.provider})
}
fn route_value(s: &Store, r: &Route) -> Result<Value> {
    Ok(json!({"id":r.id,"from":r.from.label(),"to":r.to.label(),
    "policy":if r.policy.guidance{"guidance"}else{"busy"},"enabled":r.enabled,"reviewed":r.approved.is_some(),"excluded":r.excluded,"rules":r.policy,"health":s.health(&r.id)?}))
}
fn route_list(s: &Store) -> Result<Vec<Value>> {
    s.routes()?.iter().map(|r| route_value(s, r)).collect()
}
fn secret(stdin: bool, required: bool) -> Result<Option<String>> {
    if !stdin && !required {
        return Ok(None);
    }
    let input = if stdin {
        let mut data = String::new();
        io::stdin().take(8193).read_to_string(&mut data)?;
        ensure!(data.len() <= 8192, "Credential is too long");
        data.trim_end_matches(['\n', '\r']).to_owned()
    } else {
        rpassword::prompt_password("App-specific password: ")?
    };
    ensure!(!required || !input.is_empty(), "A credential is required");
    Ok(if input.is_empty() { None } else { Some(input) })
}
fn open_auth_browser(url: &str) -> Result<()> {
    webbrowser::open(url).context("Could not open the system browser for authorization")?;
    Ok(())
}
fn connect(
    s: &Store,
    kind: Kind,
    name: String,
    client: Option<String>,
    user: Option<String>,
    stdin: bool,
    verify_readers: bool,
) -> Result<Value> {
    ensure!(
        !name.is_empty()
            && name.trim() == name
            && name.chars().count() <= 80
            && !name.contains('/')
            && !name.chars().any(char::is_control),
        "Use a name up to 80 characters, without slashes, control characters or surrounding spaces"
    );
    ensure!(
        !s.accounts()?.iter().any(|a| a.id == name),
        "This account name is already connected"
    );
    let provider = match kind {
        Kind::Google => ProviderKind::Google,
        Kind::Outlook => ProviderKind::Outlook,
        Kind::Icloud => ProviderKind::Icloud,
    };
    let account = Account { id: name, provider };
    ensure!(
        !verify_readers || provider == ProviderKind::Outlook,
        "Reader verification is an optional Microsoft work/school permission"
    );
    let vault = s.vault(&account)?;
    let identity = match provider {
        ProviderKind::Icloud => {
            let apple = user.context("Enter the Apple account email with --username")?;
            let pass = secret(stdin, true)?.context("An app-specific password is required")?;
            calendar_sync_providers::connect_icloud(&vault, &apple, &pass)?;
            apple
        }
        _ => {
            let default_id = match provider {
                ProviderKind::Google => option_env!("SCS_GOOGLE_CLIENT_ID"),
                _ => option_env!("SCS_MICROSOFT_CLIENT_ID"),
            };
            let id=client.as_deref().or(default_id).filter(|s|!s.is_empty()).context("This build has no provider registration. Use a supported device account or a publisher-configured build.")?;
            let private = secret(stdin, false)?;
            calendar_sync_providers::connect_viewer(
                &vault,
                id,
                private
                    .as_deref()
                    .or(option_env!("SCS_GOOGLE_DESKTOP_SECRET")
                        .filter(|_| provider == ProviderKind::Google)),
                verify_readers,
                open_auth_browser,
            )?
        }
    };
    if let Err(e) = s.add_account(&account) {
        let _ = calendar_sync_providers::disconnect(&vault);
        return Err(e);
    }
    Ok(
        json!({"account":account_value(&account),"identity":identity,"observation":migration::observing(s)?}),
    )
}

fn set_observation(store: &Store, observe: bool) -> Result<()> {
    let _lock = store.lock()?;
    if observe {
        migration::set_observing(store, true)?;
        coordination::set_observing(store, true).context(
            "This device is observing. The shared authority has not confirmed observation on other devices"
        )?;
    } else {
        coordination::set_observing(store, false)?;
        migration::set_observing(store, false)?;
    }
    Ok(())
}

fn require_original_edit(store: &Store) -> Result<()> {
    ensure!(
        !migration::observing(store)?,
        "Read-only Notion observation is on. Calendar edits are disabled."
    );
    ensure!(
        !coordination::attached(store)?,
        "Use the original calendar app to edit an appointment while these computers share sync duties."
    );
    Ok(())
}

fn publish_config(store: &Store) -> Result<()> {
    if !migration::observing(store)? {
        coordination::publish(store)?;
    }
    Ok(())
}

fn before_config_change(store: &Store) -> Result<()> {
    if !migration::observing(store)? {
        coordination::require_current_config(store)?;
    }
    Ok(())
}
fn config(s: &Store, command: Routes) -> Result<Value> {
    if let Routes::List = command {
        return Ok(json!({"routes":route_list(s)?}));
    }
    if let Routes::Remove {
        ref route,
        dry_run: true,
        ..
    } = command
    {
        return engine::retirement_preview(s, &s.route(route)?);
    }
    let _lock = s.lock()?;
    before_config_change(s)?;
    let route = match command {
        Routes::Mesh { calendars } => {
            ensure!(
                calendars.len() >= 2,
                "Select two or more distinct calendars"
            );
            let mut endpoints = Vec::new();
            let mut physical = BTreeSet::new();
            for value in calendars {
                let ep = Endpoint::parse(&value)?;
                let account = s.account(&ep.account)?;
                ensure!(
                    physical.insert((format!("{:?}", account.provider), ep.calendar.clone())),
                    "Select each physical calendar once"
                );
                endpoints.push(ep);
            }
            let mut routes = Vec::new();
            for from in &endpoints {
                for to in &endpoints {
                    if from != to {
                        routes.push(Route::new(from.clone(), to.clone(), Policy::default())?);
                    }
                }
            }
            let created = s.add_missing_routes(&routes)?;
            publish_config(s)?;
            return Ok(
                json!({"created":created,"existing":routes.len()-created,"routes":route_list(s)?}),
            );
        }
        Routes::Add { from, to, rules } => {
            let from = Endpoint::parse(&from)?;
            let to = Endpoint::parse(&to)?;
            let a = s.account(&from.account)?;
            let b = s.account(&to.account)?;
            ensure!(
                a.provider != b.provider || from.calendar != to.calendar,
                "Select different physical calendars"
            );
            let r = Route::new(from, to, rules.make())?;
            ensure!(
                !s.routes()?.iter().any(|x| x.id == r.id),
                "This route already exists"
            );
            r
        }
        Routes::Policy { route, rules } => {
            let mut r = s.route(&route)?;
            r.policy = rules.make();
            r.approved = None;
            r
        }
        Routes::Override {
            route,
            source_ref,
            category,
            revision,
        } => {
            let source_ref = source_ref.to_ascii_lowercase();
            valid_source_ref(&source_ref)?;
            let mut r = s.route(&route)?;
            let choice = (category != "clear")
                .then(|| category.parse::<Category>())
                .transpose()?;
            r.correct(&source_ref, choice, revision.as_deref())?;
            r
        }
        Routes::Exclude {
            route,
            source_ref,
            undo,
        } => {
            let source_ref = source_ref.to_ascii_lowercase();
            valid_source_ref(&source_ref)?;
            let mut r = s.route(&route)?;
            if undo {
                r.excluded.remove(&source_ref);
            } else {
                r.excluded.insert(source_ref);
            }
            r.approved = None;
            r
        }
        Routes::Remove {
            route,
            confirm,
            keep_route,
            ..
        } => {
            let mut r = s.route(&route)?;
            ensure!(
                !r.enabled && confirm,
                "Pause the route first and confirm removal with --confirm"
            );
            engine::retire(s, &r)?;
            if keep_route {
                let tx = s.db().unchecked_transaction()?;
                r.approved = None;
                s.save_route(&r)?;
                tx.execute("DELETE FROM previews WHERE route=?1", [&r.id])?;
                s.report(&r.id, "retired", json!({"kept_route":true}))?;
                tx.commit()?;
                publish_config(s)?;
                return Ok(json!({"retired":r.id,"kept_route":true,"enabled":false}));
            }
            s.forget_route(&r.id)?;
            publish_config(s)?;
            return Ok(json!({"removed":r.id}));
        }
        Routes::List => unreachable!(),
    };
    s.save_route(&route)?;
    publish_config(s)?;
    route_value(s, &route)
}
fn valid_source_ref(value: &str) -> Result<()> {
    ensure!(
        value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit()),
        "Use the source reference from preview"
    );
    Ok(())
}

fn run(command: Command, dir: Option<PathBuf>) -> Result<Value> {
    if calendar_sync_providers::STORE_EDITION {
        if matches!(
            &command,
            Command::Service {
                command: service::ServiceCommand::Install { dry_run: true }
            }
        ) {
            return Ok(
                json!({"dry_run":true,"service":"SMAppService.mainAppService","interval":300,"active_while_open":true,"requires_consent":true}),
            );
        }
        ensure!(
            !matches!(&command, Command::Service { .. } | Command::Watch { .. }),
            "Use Calendar’s built-in startup controls on this Mac."
        );
        ensure!(
            !matches!(
                &command,
                Command::Pilot { .. } | Command::Coordination { .. }
            ),
            "Paired workers are unavailable in the App Store app."
        );
        #[cfg(target_os = "macos")]
        ensure!(
            !matches!(
                &command,
                Command::PairedSettings { .. }
                    | Command::Mac {
                        action: mac::Action::Compare {
                            match_local_blocks: true,
                            ..
                        }
                    }
            ),
            "This operation requires a separate private installation."
        );
    }
    match command {
        #[cfg(target_os = "macos")]
        Command::Mac { action } => {
            ensure!(
                BUILD_MODE == BuildMode::Standard,
                "Device calendars are disabled in test builds"
            );
            ensure!(
                dir.is_none()
                    || !matches!(
                        action,
                        mac::Action::Compare {
                            match_local_blocks: true,
                            ..
                        }
                    ),
                "Local matching is only available in the default Mac profile"
            );
            return mac::read(action);
        }
        Command::Agenda {
            from,
            days,
            story: true,
            ..
        } => return agenda::story(from.unwrap_or(agenda::example_day()), days),
        Command::Agenda {
            from,
            days,
            sample: true,
            ..
        } => {
            return agenda::invented(
                from.unwrap_or(chrono::NaiveDate::from_ymd_opt(2027, 3, 16).unwrap()),
                days,
            );
        }
        Command::Demo {
            scenario,
            fresh,
            google_audience,
            google_view,
        } => {
            if google_audience.is_none() && google_view.is_none() {
                if fresh {
                    let profile = match dir.as_ref() {
                        Some(path) => path.to_path_buf(),
                        None => calendar_sync_providers::profile_dirs()
                            .context("Could not locate the user data directory")?
                            .data_local_dir()
                            .to_path_buf(),
                    };
                    calendar_sync_core::model::Model::profile(&profile)?;
                }
                return demo(&scenario, fresh);
            }
            ensure!(
                !fresh && scenario == "normal",
                "Google views use the fixed invented day"
            );
            let mut data = calendar_sync_core::sample::google_demo(
                google_audience.as_deref().unwrap_or("unapproved"),
                google_view.as_deref().unwrap_or("calendar"),
            )?;
            data["timezone"] = json!("America/New_York");
            for row in data["rows"]
                .as_array_mut()
                .context("Missing Google demo rows")?
            {
                for field in ["start", "end"] {
                    let timestamp = chrono::DateTime::parse_from_rfc3339(
                        row[field].as_str().context("Missing sample time")?,
                    )?;
                    row[field] = json!(
                        timestamp
                            .with_timezone(&chrono_tz::America::New_York)
                            .to_rfc3339()
                    );
                }
            }
            return Ok(data);
        }
        Command::Model { command } => return service::model(dir.as_deref(), command),
        _ => {}
    }
    ensure!(
        (BUILD_MODE != BuildMode::GoogleCoordinationPilot
            && !matches!(command, Command::Pilot { .. }))
            || dir.is_some(),
        "Use --data-dir with a dedicated physical pilot profile"
    );
    let native_profile = cfg!(target_os = "macos")
        && !calendar_sync_providers::STORE_EDITION
        && dir.is_none()
        && BUILD_MODE == BuildMode::Standard;
    let dir = match dir {
        Some(d) => d,
        None => calendar_sync_providers::profile_dirs()
            .context("Could not locate the user data directory")?
            .data_local_dir()
            .to_path_buf(),
    };
    calendar_sync_core::model::Model::profile(&dir)?;
    #[cfg(target_os = "macos")]
    if let Command::PairedSettings { action } = command {
        ensure!(
            native_profile,
            "Paired settings are available only in the installed profile"
        );
        return paired_settings::run(&dir, &action);
    }
    // Registration belongs to the OS. A missing or unreadable calendar
    // database must not prevent a user from stopping the background job.
    if let Command::Service { command } = command {
        ensure!(
            BUILD_MODE != BuildMode::GoogleCoordinationPilot
                || matches!(
                    command,
                    service::ServiceCommand::Status
                        | service::ServiceCommand::Install { dry_run: true }
                ),
            "Use watch in the physical pilot profile. System background registration belongs to the installed product."
        );
        if matches!(command, service::ServiceCommand::Install { dry_run: false }) {
            pilot::check_service_profile(&dir, BUILD_MODE)?;
        }
        return service::run(&dir, command);
    }
    if let Command::Pilot { action } = command {
        return pilot::run(&dir, BUILD_MODE, action);
    }
    let (_profile_lock, s) = pilot::open(&dir, BUILD_MODE)?;
    if matches!(
        &command,
        Command::Connect { .. }
            | Command::OwnerAction { .. }
            | Command::Resolve
            | Command::Reconnect { .. }
            | Command::Disconnect { .. }
            | Command::AuthorizeReaders { .. }
            | Command::AuthorizeWrites { .. }
    ) {
        calendar_sync_providers::require_calendar_credentials()?;
    }
    match command {
        Command::Coordination { command } => coordination::run(&s, command),
        Command::Migration { action } => migration::run(&s, action),
        Command::Status => {
            #[cfg(target_os = "macos")]
            let local = if calendar_sync_providers::STORE_EDITION {
                Vec::new()
            } else if native_profile {
                local_workers::reports(&dir, chrono::Utc::now().timestamp())
            } else if BUILD_MODE == BuildMode::Standard {
                // An explicit profile can supply its own isolated pair. Never
                // fall back to reports from the signed-in user's installation.
                paired_health::report(&dir, chrono::Utc::now().timestamp())
                    .into_iter()
                    .collect()
            } else {
                Vec::new()
            };
            #[cfg(not(target_os = "macos"))]
            let local: Vec<Value> = Vec::new();
            Ok(
                json!({"accounts":s.accounts()?.iter().map(account_value).collect::<Vec<_>>(),"routes":route_list(&s)?,"local_workers":local,"build_mode":BUILD_MODE,"disposable_calendars":BUILD_MODE.disposable_calendars(),"disposable_providers":BUILD_MODE == BuildMode::Disposable,
                "migration":migration::status(&s)?,"coordination":coordination::status(&s).unwrap_or_else(|e|
                    json!({"role":"unknown","error":e.to_string()}))}),
            )
        }
        Command::Accounts => {
            Ok(json!({"accounts":s.accounts()?.iter().map(account_value).collect::<Vec<_>>()}))
        }
        Command::MyAgenda(options) => my_agenda::run(&s, native_profile, options),
        Command::Agenda {
            from,
            days,
            track_changes: true,
            ..
        } => agenda::refresh(
            &s,
            from.unwrap_or_else(|| chrono::Local::now().date_naive()),
            days,
        ),
        Command::Agenda { from, days, .. } => agenda::read(
            &s,
            from.unwrap_or_else(|| chrono::Local::now().date_naive()),
            days,
        ),
        Command::Resolve => review::resolve(&s),
        Command::OwnerAction { confirm } => {
            ensure!(
                BUILD_MODE == BuildMode::Standard,
                "The standalone editor requires a standard calendar profile."
            );
            ensure!(
                !s.dir.join("paired-live").try_exists()?,
                "Choose the enrolled calendar in this app to edit on a paired Mac."
            );
            require_original_edit(&s)?;
            owner::run(&s, confirm)
        }
        Command::EditTitle {
            calendar,
            event,
            revision,
            confirm,
        } => agenda::edit_title(&s, &calendar, &event, &revision, confirm),
        Command::Calendars { account } => {
            Ok(json!({"calendars":Provider::open(&s.provider_account(&account)?)?.calendars()?}))
        }
        Command::Connect {
            provider,
            name,
            client_id,
            username,
            secret_stdin,
            verify_readers,
        } => {
            let _account_guard = s.account_lock()?;
            connect(
                &s,
                provider,
                name,
                client_id,
                username,
                secret_stdin,
                verify_readers,
            )
        }
        Command::Reconnect { account } => {
            let _account_guard = s.account_lock()?;
            let principal = s.provider_account(&account)?;
            let observing = migration::observing(&s)?;
            let identity = calendar_sync_providers::reconnect_calendar(
                &principal,
                observing,
                open_auth_browser,
                || {
                    let lock = s.lock()?;
                    let current = s.provider_account(&account)?;
                    ensure!(
                        current.id == principal.id
                            && current.provider == principal.provider
                            && observing == migration::observing(&s)?,
                        "Account or access changed. No reconnection was saved."
                    );
                    Ok(lock)
                },
            )?;
            Ok(
                json!({"account":account_value(&s.account(&account)?),"identity":identity,"reconnected":true}),
            )
        }
        Command::AuthorizeReaders { account } => {
            let _account_guard = s.account_lock()?;
            let _lock = s.lock()?;
            calendar_sync_providers::authorize_readers(
                &s.provider_account(&account)?,
                migration::observing(&s)?,
                open_auth_browser,
            )?;
            Ok(json!({"account":account,"reader_verification":true}))
        }
        Command::AuthorizeWrites { account } => {
            let _account_guard = s.account_lock()?;
            let _lock = s.lock()?;
            ensure!(
                !migration::observing(&s)?,
                "Leave read-only observation before requesting event write access."
            );
            calendar_sync_providers::authorize_writes(
                &s.provider_account(&account)?,
                open_auth_browser,
            )?;
            Ok(json!({"account":account,"event_write_access":true}))
        }
        Command::Disconnect { account } => {
            let _account_guard = s.account_lock()?;
            let _lock = s.lock()?;
            ensure!(
                !s.routes()?
                    .iter()
                    .any(|r| r.from.account == account || r.to.account == account),
                "Remove this account's routes first"
            );
            let provider = s.provider_account(&account)?;
            let (_agenda_guard, modified) = my_agenda::disconnect(&s, &account)?;
            calendar_sync_providers::disconnect(&provider)?;
            s.forget_account(&account)?;
            Ok(json!({"disconnected":account,"modified_agenda":modified}))
        }
        Command::Route { command } => config(&s, command),
        Command::Preview { route, viewer } => engine::preview(&s, route.as_deref(), viewer),
        Command::Enable { route, approval } => {
            let _lock = s.lock()?;
            let direction = s.route(&route)?;
            ensure!(
                !migration::observing(&s)?,
                "Leave read-only observation before enabling a direction."
            );
            before_config_change(&s)?;
            let result = engine::enable(&s, &direction, &approval)?;
            publish_config(&s)?;
            Ok(result)
        }
        Command::Pause { route } => {
            let _lock = s.lock()?;
            before_config_change(&s)?;
            let mut r = s.route(&route)?;
            r.enabled = false;
            s.save_route(&r)?;
            publish_config(&s)?;
            route_value(&s, &r)
        }
        Command::Sync { route } => sync_pass(&s, route.as_deref()),
        Command::Watch { interval } => loop {
            match sync_pass(&s, None) {
                Ok(value) => println!("{value}"),
                Err(_) => eprintln!("Sync could not complete. See route status for details."),
            }
            std::thread::sleep(Duration::from_secs(interval));
        },
        Command::Service { .. } => unreachable!(),
        _ => unreachable!(),
    }
}
fn sync_pass(s: &Store, route: Option<&str>) -> Result<Value> {
    let mut result = engine::sync(s, route);
    let settled = result.as_ref().is_ok_and(|x| {
        x["errors"].as_array().is_some_and(Vec::is_empty)
            && x.get("authority_unavailable").is_none()
    });
    let outcome = my_agenda::scheduled(s, "connected", settled);
    if let Ok(report) = &mut result {
        match outcome {
            Ok(status) if status["enabled"] == true || status["review"] == true => {
                report["agenda"] = status
            }
            Err(_) => report["agenda"] = json!({"review":true}),
            _ => {}
        }
    }
    result
}
fn print_human(value: &Value) {
    if migration::print_human(value) {
        return;
    }
    if let Some(items) = value["items"].as_array() {
        if value["complete"] == false {
            println!("Incomplete agenda. Review uncertain entries before booking.");
        }
        if let (Some(missing), Some(excluded)) =
            (value["unresolved"].as_u64(), value["omitted"].as_u64())
        {
            println!("{missing} unresolved · {excluded} omitted");
        }
        for event in items {
            println!(
                "{} – {}   {}  [{}]",
                event["start"].as_str().unwrap_or(""),
                event["end"].as_str().unwrap_or(""),
                event["title"].as_str().unwrap_or("Busy"),
                event["calendar"].as_str().unwrap_or("")
            );
            if let Some(copies) = event["copies"].as_array() {
                for copy in copies {
                    println!(
                        "    {}  ·  {}",
                        copy["calendar"].as_str().unwrap_or(""),
                        copy["title"].as_str().unwrap_or("Busy")
                    );
                }
            }
        }
        if let Some(errors) = value["errors"].as_array() {
            for error in errors {
                eprintln!(
                    "Calendar unavailable: {}",
                    error["error"].as_str().unwrap_or("Read failed")
                );
            }
        }
        if let Some(token) = value["approval"].as_str() {
            println!("Review token · {token}");
        }
        if items.is_empty() {
            println!("No events visible in this interval.");
        }
        return;
    }
    if let Some(rows) = value["rows"].as_array() {
        if value["invented"] == true {
            println!(
                "Invented calendars · {}\n",
                value["classification"].as_str().unwrap_or("sample")
            );
            if let Some(view) = value["google_view"].as_str() {
                println!("March 16, 2027 · Eastern time · {view} · every block is busy");
                if view == "free-busy" {
                    println!("Free/busy access hides scheduling instructions.");
                } else if value["google_audience"] != "approved" {
                    println!("Guidance is hidden until both title readers are approved.");
                }
            }
        }
        for row in rows {
            let dest = row["destination"].as_str().unwrap_or("");
            println!(
                "{} – {}  {:<24} {}",
                row["start"].as_str().unwrap_or(""),
                row["end"].as_str().unwrap_or(""),
                dest,
                row["title"].as_str().unwrap_or("")
            );
        }
        if let Some(token) = value["approval"].as_str() {
            println!("\nRoute approval: {token}");
        }
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(value).expect("JSON value")
        );
    }
}
fn main() {
    if cfg!(feature = "mac-app-store")
        && std::env::args_os()
            .skip(1)
            .eq([std::ffi::OsString::from("--store-identity")])
    {
        println!("{}", calendar_sync_providers::APP_ID);
        return;
    }
    let cli = Cli::parse();
    match run(cli.command, cli.data_dir) {
        Ok(value) => {
            if cli.json {
                println!("{value}");
            } else {
                print_human(&value);
            }
            if value["synced"].is_array()
                && value["errors"].as_array().is_some_and(|e| !e.is_empty())
            {
                std::process::exit(1);
            }
        }
        Err(e) => {
            if cli.json {
                eprintln!("{}", json!({"error":e.to_string()}));
            } else {
                eprintln!("Calendar Sync: {e}");
            }
            std::process::exit(1);
        }
    }
}
