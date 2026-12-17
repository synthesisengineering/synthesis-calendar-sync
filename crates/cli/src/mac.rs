use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use serde_json::Value;
use std::process::{Command, Stdio};

#[derive(Subcommand)]
pub enum Action {
    /// Ask macOS for permission and list local calendar names and keys. Reads no events.
    List,
    /// Compare busy times. Pass --calendar once for each selected key from mac list.
    Compare {
        #[arg(long, required = true)]
        calendar: Vec<String>,
        #[arg(long)]
        from: Option<chrono::NaiveDate>,
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..=93))]
        days: u64,
        /// Include private titles and dates in the local result.
        #[arg(long)]
        include_agenda: bool,
        /// Group eligible Busy entries using this Mac's private ownership receipts.
        #[arg(long, requires = "include_agenda")]
        match_local_blocks: bool,
    },
}

pub fn read(action: Action) -> Result<Value> {
    let helper = std::env::current_exe()?.with_file_name("MacCalendarReader");
    ensure!(
        helper.is_file(),
        "Install the Mac app to compare device calendars."
    );
    let mut reader = Command::new(helper);
    match action {
        Action::List => {
            reader.arg("list");
        }
        Action::Compare {
            calendar,
            from,
            days,
            include_agenda,
            match_local_blocks,
        } => {
            ensure!(
                !calendar.is_empty()
                    && calendar
                        .iter()
                        .all(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())),
                "Select calendar keys from mac list"
            );
            reader
                .arg(if match_local_blocks {
                    "linked-agenda"
                } else if include_agenda {
                    "agenda"
                } else {
                    "compare"
                })
                .arg(
                    from.unwrap_or_else(|| chrono::Local::now().date_naive())
                        .to_string(),
                )
                .arg(days.to_string())
                .args(calendar);
        }
    }
    let output = reader
        .stdin(Stdio::null())
        .output()
        .context("Could not start the Mac calendar reader")?;
    let result: Value = serde_json::from_slice(&output.stdout).context(
        "The Mac calendar reader did not respond. Check Calendar access in System Settings.",
    )?;
    ensure!(
        output.status.success() && result.get("error").is_none(),
        "{}",
        result["error"]
            .as_str()
            .unwrap_or("Cannot read device calendars")
    );
    ensure!(result["read_only"] == true, "Incomplete calendar response");
    Ok(result)
}
