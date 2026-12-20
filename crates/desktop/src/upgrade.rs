//! Identify an exchanged bundle even if its version number is unchanged.
//! This is a freshness check. The credential and editor checks still apply.
use eframe::egui;
use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

pub const CHANGED: &str = "An update replaced this window’s calendar tools. Keep your draft, then reopen Synthesis Calendar. Nothing was sent by this action.";
#[derive(Clone, PartialEq)]
struct File {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64),
}
impl File {
    fn read(path: &Path) -> Option<Self> {
        let meta = path.metadata().ok()?;
        if !meta.is_file() {
            return None;
        }
        Some(Self {
            path: path.to_owned(),
            size: meta.len(),
            modified: meta.modified().ok()?,
            #[cfg(unix)]
            identity: {
                use std::os::unix::fs::MetadataExt;
                (meta.dev(), meta.ino())
            },
        })
    }
    fn changed(&self) -> bool {
        Self::read(&self.path).as_ref() != Some(self)
    }
}
#[derive(Clone)]
pub struct Launch(Vec<File>);
impl Launch {
    pub fn record(exe: &Path, cli: &Path) -> Result<Self, String> {
        let mut files = vec![
            File::read(exe).ok_or("Missing desktop program")?,
            File::read(cli).ok_or("Missing calendar tools")?,
        ];
        if let Some(script) = cli
            .parent()
            .and_then(Path::parent)
            .and_then(|parent| File::read(&parent.join("Resources/owner_events.py")))
        {
            files.push(script);
        }
        Ok(Self(files))
    }
    pub fn changed(&self) -> bool {
        self.0.iter().any(File::changed)
    }
}
pub fn notice(ctx: &egui::Context, draft: bool) {
    egui::TopBottomPanel::top("new-calendar-version").show(ctx,|ui|{
        ui.strong("A new version of Synthesis Calendar is installed");
        if calendar_sync_providers::STORE_EDITION {
            ui.label(if draft {"Save your draft before closing. Reopen Calendar to use the new tools and resume scheduled checks."} else {"Reopen Calendar to use the new tools and resume scheduled checks."});
            return;
        }
        ui.label(if draft {"Keep your draft in encrypted storage or copy your changes before closing this window. Open the updated app to send. Background sync continues."}else{"Reopen Synthesis Calendar to use the updated tools. This window shows the last read. Background sync continues."});
    });
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn changed_components_invalidate_the_old_window() {
        let folder = std::env::temp_dir().join(format!(
            "sc-day-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&folder).unwrap();
        let (exe, cli) = (folder.join("desktop"), folder.join("cli"));
        std::fs::write(&exe, b"v1").unwrap();
        std::fs::write(&cli, b"original").unwrap();
        let before = Launch::record(&exe, &cli).unwrap();
        assert!(!before.changed());
        std::fs::rename(&cli, folder.join("previous")).unwrap();
        std::fs::write(&cli, b"updated").unwrap();
        let next = Launch::record(&exe, &cli).unwrap();
        assert!(before.changed() && !next.changed());
        for f in [exe, cli, folder.join("previous")] {
            std::fs::remove_file(f).unwrap();
        }
        std::fs::remove_dir(folder).unwrap();
    }
}
