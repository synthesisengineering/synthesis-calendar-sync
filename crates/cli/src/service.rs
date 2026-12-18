//! Per-user background runner. The installer never connects or enables a route.
use anyhow::{Context, Result, ensure};
use clap::Subcommand;
mod classifier;
mod managed;
pub(crate) use classifier::model;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Subcommand)]
pub enum ServiceCommand {
    Install {
        #[arg(long)]
        dry_run: bool,
    },
    Status,
    Uninstall {
        /// Uninstall the application managing this user's job, including custom profiles.
        #[arg(long)]
        installed_app: bool,
    },
}
const MARK: &str = "Synthesis Calendar Sync managed background worker";

#[cfg(any(windows, test))]
fn windows_xml(text: &str) -> Vec<u8> {
    std::iter::once(0xfeff)
        .chain(text.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn definition_text(bytes: Vec<u8>) -> Result<String> {
    if let Some(encoded) = bytes.strip_prefix(&[0xff, 0xfe]) {
        let (pairs, remainder) = encoded.as_chunks::<2>();
        ensure!(remainder.is_empty(), "Incomplete UTF-16 service definition");
        let words: Vec<_> = pairs.iter().copied().map(u16::from_le_bytes).collect();
        return Ok(String::from_utf16(&words)?);
    }
    Ok(String::from_utf8(bytes)?)
}

fn command(program: &str, args: &[&str]) -> Result<std::process::Output> {
    Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("Could not run {program}"))
}
fn required(program: &str, args: &[&str]) -> Result<()> {
    let result = command(program, args)?;
    ensure!(
        result.status.success(),
        "{program} failed: {}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    Ok(())
}
fn text(p: &Path) -> Result<&str> {
    p.to_str()
        .context("The installation path must be valid Unicode")
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    const ID: &str = "org.synthesiswork.calendar-sync";
    pub fn file(_: &Path) -> Result<PathBuf> {
        Ok(directories::BaseDirs::new()
            .context("No home directory")?
            .home_dir()
            .join("Library/LaunchAgents")
            .join(format!("{ID}.plist")))
    }
    pub fn definition(exe: &Path, dir: &Path) -> Result<String> {
        Ok(format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>Label</key><string>{ID}</string><key>Description</key><string>{MARK}</string>
<key>ProgramArguments</key><array><string>{}</string><string>--data-dir</string><string>{}</string><string>watch</string></array>
<key>RunAtLoad</key><true/><key>KeepAlive</key><true/><key>ThrottleInterval</key><integer>30</integer></dict></plist>
"#,
            xml(text(exe)?),
            xml(text(dir)?)
        ))
    }
    fn domain() -> Result<String> {
        let uid = command("/usr/bin/id", &["-u"])?;
        ensure!(uid.status.success(), "Could not determine current user");
        Ok(format!(
            "gui/{}",
            String::from_utf8(uid.stdout)?.trim().parse::<u32>()?
        ))
    }
    pub fn active() -> Result<bool> {
        Ok(
            command("/bin/launchctl", &["print", &format!("{}/{ID}", domain()?)])?
                .status
                .success(),
        )
    }
    pub fn stop(_: &Path) -> Result<()> {
        if active()? {
            required(
                "/bin/launchctl",
                &["bootout", &format!("{}/{ID}", domain()?)],
            )?;
        }
        Ok(())
    }
    pub fn start(path: &Path) -> Result<()> {
        required("/bin/launchctl", &["bootstrap", &domain()?, text(path)?])
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    const UNIT: &str = "synthesis-calendar-sync.service";
    pub fn file(_: &Path) -> Result<PathBuf> {
        Ok(directories::BaseDirs::new()
            .context("No user config directory")?
            .config_dir()
            .join("systemd/user")
            .join(UNIT))
    }
    pub(super) fn quote(s: &str) -> Result<String> {
        ensure!(
            !s.contains(['\n', '\r', '\0']),
            "Unsupported character in service path"
        );
        Ok(format!(
            "\"{}\"",
            s.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('%', "%%")
                .replace('$', "$$")
        ))
    }
    pub fn definition(exe: &Path, dir: &Path) -> Result<String> {
        Ok(format!(
            "[Unit]\nDescription={MARK}\nAfter=network-online.target\n\n[Service]\nType=simple\nExecStart={} --data-dir {} watch\nRestart=on-failure\nRestartSec=30\n\n[Install]\nWantedBy=default.target\n",
            quote(text(exe)?)?,
            quote(text(dir)?)?
        ))
    }
    pub fn active() -> Result<bool> {
        Ok(
            command("systemctl", &["--user", "is-active", "--quiet", UNIT])?
                .status
                .success(),
        )
    }
    pub fn stop(_: &Path) -> Result<()> {
        required("systemctl", &["--user", "disable", "--now", UNIT])
    }
    pub fn start(_: &Path) -> Result<()> {
        required("systemctl", &["--user", "daemon-reload"])?;
        required("systemctl", &["--user", "enable", "--now", UNIT])
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::*;
    const TASK: &str = "Synthesis Calendar Sync";
    pub fn file(_: &Path) -> Result<PathBuf> {
        Ok(
            directories::ProjectDirs::from("org", "Synthesis Work", "Calendar Sync")
                .context("No local application data directory")?
                .data_local_dir()
                .join("background-task.xml"),
        )
    }
    pub fn definition(exe: &Path, dir: &Path) -> Result<String> {
        let owner = command("whoami", &["/user", "/fo", "csv", "/nh"])?;
        ensure!(owner.status.success(), "Could not identify Windows login");
        let output = String::from_utf8_lossy(&owner.stdout);
        let sid = output
            .trim()
            .rsplit(',')
            .next()
            .unwrap_or("")
            .trim_matches('"');
        ensure!(
            sid.starts_with("S-1-")
                && sid
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b == b'S' || b == b'-'),
            "Could not identify Windows login SID"
        );
        let dir = text(dir)?;
        ensure!(!dir.contains('"'), "Invalid data directory");
        // A trailing path separator before a closing quote must be doubled for CommandLineToArgvW.
        let trailing = dir.chars().rev().take_while(|c| *c == '\\').count();
        let args = format!("--data-dir \"{dir}{}\" sync", "\\".repeat(trailing));
        Ok(format!(
            r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task"><RegistrationInfo><Description>{MARK}</Description></RegistrationInfo>
<Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{sid}</UserId></LogonTrigger>
<CalendarTrigger><Repetition><Interval>PT5M</Interval><Duration>P1D</Duration><StopAtDurationEnd>false</StopAtDurationEnd></Repetition><StartBoundary>2020-01-01T00:00:00</StartBoundary><Enabled>true</Enabled><ScheduleByDay><DaysInterval>1</DaysInterval></ScheduleByDay></CalendarTrigger></Triggers>
<Principals><Principal id="Author"><UserId>{sid}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
<Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><StartWhenAvailable>true</StartWhenAvailable><ExecutionTimeLimit>PT0S</ExecutionTimeLimit></Settings>
<Actions Context="Author"><Exec><Command>{}</Command><Arguments>{}</Arguments></Exec></Actions></Task>"#,
            xml(text(exe)?),
            xml(&args)
        ))
    }
    fn registered() -> Result<bool> {
        let out = command("schtasks", &["/Query", "/TN", TASK, "/XML"])?;
        if !out.status.success() {
            return Ok(false);
        }
        let raw = String::from_utf8_lossy(&out.stdout).replace('\0', "");
        let exe = std::env::current_exe()?.canonicalize()?;
        ensure!(
            raw.contains(MARK) && raw.contains(&format!("<Command>{}</Command>", xml(text(&exe)?))),
            "A different task already uses this name"
        );
        Ok(true)
    }
    pub fn active() -> Result<bool> {
        registered()
    }
    pub fn stop(_: &Path) -> Result<()> {
        if registered()? {
            // Disable future triggers first. Never unregister an in-flight catch-up
            // until Task Scheduler confirms its instances have stopped.
            let stop = r#"$ErrorActionPreference='Stop'
$scheduler=New-Object -ComObject Schedule.Service
$scheduler.Connect()
$folder=$scheduler.GetFolder('\')
$task=$folder.GetTask('Synthesis Calendar Sync')
$task.Enabled=$false
if ($task.GetInstances(0).Count -gt 0) { $task.Stop(0) }
$deadline=[DateTime]::UtcNow.AddSeconds(30)
while ($task.GetInstances(0).Count -gt 0) {
  if ([DateTime]::UtcNow -ge $deadline) { throw 'Scheduled synchronization is still stopping. Retry removal.' }
  Start-Sleep -Milliseconds 200
}
$folder.DeleteTask('Synthesis Calendar Sync',0)"#;
            required(
                "powershell.exe",
                &["-NoProfile", "-NonInteractive", "-Command", stop],
            )?;
        }
        Ok(())
    }
    pub fn start(path: &Path) -> Result<()> {
        let _ = registered()?;
        required(
            "schtasks",
            &["/Create", "/TN", TASK, "/XML", text(path)?, "/F"],
        )?;
        required("schtasks", &["/Run", "/TN", TASK])
    }
}

pub fn run(dir: &Path, action: ServiceCommand) -> Result<Value> {
    let path = platform::file(dir)?;
    let exe = std::env::current_exe()?.canonicalize()?;
    if matches!(action, ServiceCommand::Install { dry_run: true }) {
        let definition = platform::definition(&exe, &std::path::absolute(dir)?)?;
        return Ok(json!({"dry_run":true,"path":path,"definition":definition}));
    }
    let existed = match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(
                meta.is_file(),
                "The startup definition must be a regular file"
            );
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };
    let saved = if existed {
        let saved = definition_text(fs::read(&path)?)?;
        ensure!(
            saved.contains(MARK),
            "A different service owns the existing definition"
        );
        Some(saved)
    } else {
        None
    };
    let active = platform::active()?;
    let matches_installation = if let Some(saved) = saved.as_deref() {
        let profile = match dir.canonicalize() {
            Ok(dir) => dir,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => std::path::absolute(dir)?,
            Err(error) => return Err(error.into()),
        };
        saved == platform::definition(&exe, &profile)?
    } else {
        !active
    };
    match action {
        ServiceCommand::Status => Ok(
            json!({"installed":existed,"registered":active,"matches_installation":matches_installation,"path":path}),
        ),
        ServiceCommand::Uninstall { installed_app } => {
            let same_program = if installed_app && let Some(saved) = &saved {
                #[cfg(target_os = "windows")]
                let marker = format!(
                    "<Command>{}</Command><Arguments>--data-dir ",
                    xml(text(&exe)?)
                );
                #[cfg(target_os = "macos")]
                let marker = format!(
                    "<array><string>{}</string><string>--data-dir</string>",
                    xml(text(&exe)?)
                );
                #[cfg(target_os = "linux")]
                let marker = format!("ExecStart={} --data-dir ", platform::quote(text(&exe)?)?);
                saved.contains(&marker)
            } else {
                false
            };
            ensure!(
                matches_installation || same_program,
                "A different app or profile manages this background job. Remove it from the original installation."
            );
            if existed {
                platform::stop(&path)?;
                fs::remove_file(&path)?;
            }
            Ok(json!({"installed":false}))
        }
        ServiceCommand::Install { .. } => {
            ensure!(
                matches_installation,
                "This computer already has a different startup job. Open the active installation to manage it."
            );
            if active {
                return Ok(json!({"installed":true,"path":path}));
            }
            if !existed {
                fs::create_dir_all(dir)?;
                let definition = platform::definition(&exe, &dir.canonicalize()?)?;
                fs::create_dir_all(path.parent().context("Invalid service definition path")?)?;
                #[cfg(windows)]
                let encoded = windows_xml(&definition);
                #[cfg(not(windows))]
                let encoded = definition.as_bytes().to_vec();
                // Never overwrite an intervening registration from another channel.
                use std::io::Write;
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)?;
                file.write_all(&encoded)?;
                file.sync_all()?;
            }
            platform::start(&path)?;
            Ok(json!({"installed":true,"path":path}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_scheduler_xml_round_trips_unicode_and_can_recover_a_previous_definition() {
        let task = r#"<?xml version="1.0" encoding="UTF-16"?><Task>印刷 🎺</Task>"#;
        let encoded = windows_xml(task);
        assert_eq!(&encoded[..6], &[0xff, 0xfe, b'<', 0, b'?', 0]);
        assert_eq!(definition_text(encoded.clone()).unwrap(), task);
        assert!(definition_text(encoded[..encoded.len() - 1].to_vec()).is_err());
        assert_eq!(definition_text(MARK.as_bytes().to_vec()).unwrap(), MARK);
    }
}
