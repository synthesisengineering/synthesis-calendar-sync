//! An explicit unlock keeps routine refreshes and the sample independent of the OS vault.
//! No write queue. A draft sent to a provider becomes read-only before dispatch.
use super::*;
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{fs, io::Write, path::PathBuf};
type Result<T> = std::result::Result<T, &'static str>;
const STORE: &str = "Could not save this device’s encrypted copy. Check storage and unlock again.";
const CORRUPT: &str = "This encrypted copy cannot be opened. Keep it or clear it and refresh.";
const LIMIT: usize = 32 * 1024 * 1024;
const PAGE: &str = "calendar-v1";
const DRAFT: &str = "draft-v1";

struct Vault {
    root: PathBuf,
    secret: Zeroizing<Vec<u8>>,
}
impl Vault {
    fn unlock(scope: &str) -> Result<Self> {
        if cfg!(test) {
            return Err("Vault disabled in tests");
        }
        const ERROR: &str =
            "Cannot unlock offline storage. Check the operating system’s credential vault.";
        let dirs = directories::ProjectDirs::from("org", "Synthesis Work", "Calendar Sync")
            .ok_or(ERROR)?;
        let root = dirs.data_local_dir().join("offline-v1").join(scope);
        fs::create_dir_all(&root).map_err(|_| STORE)?;
        if root.is_symlink() {
            return Err(STORE);
        }
        let entry = keyring::Entry::new("org.synthesiswork.CalendarSync.offline", scope)
            .map_err(|_| ERROR)?;
        let secret = match entry.get_secret() {
            Ok(v) if v.len() == 32 => Zeroizing::new(v),
            Err(keyring::Error::NoEntry)
                if !root.join(PAGE).exists() && !root.join(DRAFT).exists() =>
            {
                let mut v = Zeroizing::new(vec![0; 32]);
                SystemRandom::new().fill(&mut v).map_err(|_| ERROR)?;
                entry.set_secret(&v).map_err(|_| ERROR)?;
                v
            }
            _ => return Err(ERROR),
        };
        Ok(Self { root, secret })
    }
    fn cipher(&self) -> Result<aead::LessSafeKey> {
        let k =
            aead::UnboundKey::new(&aead::CHACHA20_POLY1305, &self.secret).map_err(|_| CORRUPT)?;
        Ok(aead::LessSafeKey::new(k))
    }
    fn save(&self, name: &str, value: &impl Serialize) -> Result<()> {
        let mut bytes = Zeroizing::new(serde_json::to_vec(value).map_err(|_| STORE)?);
        if bytes.len() > LIMIT - 28 {
            return Err(STORE);
        }
        let mut nonce = [0; 12];
        SystemRandom::new().fill(&mut nonce).map_err(|_| STORE)?;
        self.cipher()?
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(name.as_bytes()),
                &mut *bytes,
            )
            .map_err(|_| STORE)?;
        let path = self.root.join(name);
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let mut f = fs::File::create_new(&tmp).map_err(|_| STORE)?;
        let result = (|| -> std::io::Result<()> {
            f.write_all(&nonce)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp, &path)?;
            #[cfg(unix)]
            fs::File::open(&self.root)?.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result.map_err(|_| STORE)
    }
    fn read<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        let path = self.root.join(name);
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(m) if m.is_file() && (28..=LIMIT as u64).contains(&m.len()) => (),
            _ => return Err(CORRUPT),
        }
        let mut bytes = Zeroizing::new(fs::read(path).map_err(|_| CORRUPT)?);
        let (nonce, data) = bytes.split_at_mut_checked(12).ok_or(CORRUPT)?;
        let plain = self
            .cipher()?
            .open_in_place(
                aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| CORRUPT)?,
                aead::Aad::from(name.as_bytes()),
                data,
            )
            .map_err(|_| CORRUPT)?;
        serde_json::from_slice(plain).map(Some).map_err(|_| CORRUPT)
    }
    fn clear(&self, name: &str) -> Result<()> {
        match fs::remove_file(self.root.join(name)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            _ => Err("Could not clear the encrypted copy."),
        }
    }
}

#[derive(Deserialize)]
struct Snapshot {
    page: Page,
    anchor: NaiveDate,
    mode: Mode,
    zone: Tz,
    paired: bool,
    checked: i64,
}

/// Device settings only. Calendar identifiers, dates and content never enter this file.
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Preferences {
    mode: Mode,
    work: [u32; 2],
    quiet: [u32; 2],
    minutes: i64,
    contrast: bool,
    zoom: u32,
}

impl Preferences {
    fn path() -> Option<PathBuf> {
        if cfg!(test) {
            return None;
        }
        Some(
            directories::ProjectDirs::from("org", "Synthesis Work", "Calendar Sync")?
                .config_dir()
                .join("display-v1.json"),
        )
    }
    fn read(path: &std::path::Path) -> Option<Self> {
        let m = path.symlink_metadata().ok()?;
        if !m.is_file() || m.len() > 1024 {
            return None;
        }
        let p: Self = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        ((0..=60).contains(&p.minutes)
            && (90..=180).contains(&p.zoom)
            && [p.work, p.quiet].iter().all(|h| h[0] < 24 && h[1] <= 24))
        .then_some(p)
    }
    fn write(self, path: &std::path::Path) -> std::io::Result<()> {
        let parent = path
            .parent()
            .ok_or_else(|| std::io::Error::other("Unknown settings folder"))?;
        fs::create_dir_all(parent)?;
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let mut f = fs::File::create_new(&tmp)?;
        let result = (|| {
            f.write_all(&serde_json::to_vec(&self)?)?;
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}

pub(super) struct Daily {
    contrast: bool,
    zoom: u32,
    pub checked: Option<i64>,
    pub offline: bool,
    pub work: [u32; 2],
    quiet: [u32; 2],
    minutes: i64,
    dismissed: BTreeMap<(String, String, String), i64>,
    vault: Option<Vault>,
    pub problem: Option<&'static str>,
    pub pending: Option<Value>,
    pub locked_draft: bool,
    cache: bool,
    clear: bool,
    profile: Option<String>,
    snapshot: Option<(NaiveDate, Mode, Tz)>,
}
impl Default for Daily {
    fn default() -> Self {
        Self {
            contrast: false,
            zoom: 100,
            work: [8, 18],
            quiet: [22, 7],
            minutes: 0,
            dismissed: BTreeMap::new(),
            checked: None,
            offline: false,
            vault: None,
            problem: None,
            pending: None,
            locked_draft: false,
            cache: false,
            clear: false,
            profile: None,
            snapshot: None,
        }
    }
}
impl Daily {
    pub fn restore(&mut self) -> Mode {
        if let Some(p) = Preferences::path().as_deref().and_then(Preferences::read) {
            self.work = p.work;
            self.quiet = p.quiet;
            self.contrast = p.contrast;
            self.zoom = p.zoom;
            self.minutes = p.minutes;
            return p.mode;
        }
        Mode::Day
    }
    pub fn display(&self, ctx: &egui::Context) {
        crate::view::contrast(ctx, self.contrast);
        ctx.set_zoom_factor(self.zoom as f32 / 100.);
    }
    pub fn preferences(&self, mode: Mode) -> Preferences {
        Preferences {
            mode,
            work: self.work,
            quiet: self.quiet,
            minutes: self.minutes,
            contrast: self.contrast,
            zoom: self.zoom,
        }
    }
    pub fn update_preferences(&mut self, ctx: &egui::Context, previous: Preferences, mode: Mode) {
        let prefs = self.preferences(mode);
        if previous == prefs {
            return;
        }
        if previous.zoom != prefs.zoom || previous.contrast != prefs.contrast {
            self.display(ctx);
        }
        if let Some(path) = Preferences::path()
            && prefs.write(&path).is_err()
        {
            self.problem = Some("Could not save display settings. Check this device’s storage.");
        }
    }
    pub fn bind(&mut self, page: &Page, paired: bool, devices: &[String]) {
        use ring::digest::{SHA256, digest};
        let mut keys = if paired {
            page.owner_accounts.clone()
        } else if !devices.is_empty() {
            devices.to_vec()
        } else {
            page.calendars.keys().cloned().collect()
        };
        keys.sort();
        let profile = (!keys.is_empty() && keys.iter().all(|k| !k.is_empty())).then(|| {
            let bytes = Zeroizing::new(json!([paired, !devices.is_empty(), keys]).to_string());
            digest(&SHA256, bytes.as_bytes())
                .as_ref()
                .iter()
                .map(|v| format!("{v:02x}"))
                .collect::<String>()
        });
        if profile != self.profile {
            if self.profile.is_some() {
                *self = Self {
                    quiet: self.quiet,
                    minutes: self.minutes,
                    work: self.work,
                    zoom: self.zoom,
                    contrast: self.contrast,
                    ..Self::default()
                };
            }
            self.profile = profile;
        }
    }
    pub fn covers(&self, anchor: NaiveDate, mode: Mode, tz: Tz) -> bool {
        !self.offline || self.snapshot == Some((anchor, mode, tz))
    }
    pub fn save_page(
        &mut self,
        page: &Page,
        anchor: NaiveDate,
        mode: Mode,
        zone: Tz,
        paired: bool,
        checked: i64,
    ) {
        if self.cache
            && let Some(v) = &self.vault
            && let Err(e) = v.save(
                PAGE,
                &json!({"page":page,"anchor":anchor,"mode":mode,"zone":zone,"paired":paired,"checked":checked}),
            )
        {
            self.problem = Some(e);
        }
    }
    pub fn unlocked(&self) -> bool {
        self.vault.is_some()
    }
    pub fn draft(&mut self, value: Option<Value>, locked: bool) -> Result<()> {
        if let Some(v) = &self.vault {
            if let Some(draft) = &value {
                v.save(DRAFT, &json!({"draft":draft,"locked":locked}))?;
            } else {
                v.clear(DRAFT)?;
            }
        }
        self.pending = value;
        self.locked_draft = locked;
        Ok(())
    }
    pub fn unlock(&mut self) -> Result<()> {
        let scope = self
            .profile
            .as_deref()
            .ok_or("Verify a calendar account before unlocking offline storage.")?;
        let vault = Vault::unlock(scope)?;
        self.attach(vault)
    }
    fn attach(&mut self, vault: Vault) -> Result<()> {
        let saved = vault.read::<Value>(DRAFT)?;
        if let Some(draft) = &self.pending {
            let current = json!({"draft":draft,"locked":self.locked_draft});
            match saved {
                Some(other) if other != current => {
                    return Err(
                        "Another draft is saved on this device. Finish or discard the current draft before opening it.",
                    );
                }
                None => vault.save(DRAFT, &current)?,
                _ => {}
            }
        } else if let Some(saved) = saved {
            self.pending = Some(
                saved
                    .get("draft")
                    .filter(|v| v.is_object())
                    .ok_or(CORRUPT)?
                    .clone(),
            );
            self.locked_draft = saved["locked"] != false;
        }
        self.vault = Some(vault);
        Ok(())
    }
    fn due(&self, event: &Event, now: DateTime<Tz>) -> bool {
        let [a, b] = self.quiet;
        let h = now.hour();
        let quiet = if a > b {
            h >= a || h < b
        } else {
            (a..b).contains(&h)
        };
        if self.minutes == 0
            || quiet
            || event.all_day
            || event.standalone_copy
            || event.response.as_deref() == Some("declined")
            || needs_review(&event.review)
        {
            return false;
        }
        let Some(at) = zones::instant(&event.start, now.timezone()) else {
            return false;
        };
        let secs = (at - now).num_seconds();
        (0..=self.minutes * 60).contains(&secs)
    }
    pub fn remind(&mut self, ui: &mut Ui, page: &Page, now: DateTime<Tz>) {
        let mut shown = std::collections::BTreeSet::new();
        for event in &page.items {
            if !self.due(event, now) {
                continue;
            }
            let key = (
                event.calendar.clone(),
                event.id.clone(),
                event.start.clone(),
            );
            if !shown.insert(key.clone())
                || self
                    .dismissed
                    .get(&key)
                    .is_some_and(|t| *t > now.timestamp())
            {
                continue;
            }
            ui.push_id(&key, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(format!(
                        "{} · {}",
                        zones::instant(&event.start, now.timezone())
                            .unwrap()
                            .format("%-I:%M %p"),
                        event.title
                    ));
                    if let Some(url) = &event.video {
                        calendar_ui::open(ui, "Join", url, true);
                    }
                    for (label, until) in [
                        ("Snooze 5 min", now.timestamp() + 300),
                        ("Dismiss", i64::MAX),
                    ] {
                        if ui.small_button(label).clicked() {
                            self.dismissed.insert(key.clone(), until);
                        }
                    }
                });
            });
        }
    }
}
impl Agenda {
    pub(super) fn daily_controls(&mut self, ui: &mut Ui) {
        let mut restore = false;
        let mut retry = false;
        let mut resume = false;
        let mut enable = false;
        let tz = self.display_zone();
        let daily = &mut self.daily;
        ui.horizontal_wrapped(|ui|{
            if let Some(stamp)=daily.checked.and_then(|t|DateTime::from_timestamp(t,0)){
                muted(ui,format!("{} {}",if daily.offline || self.error.is_some() {"Last read"}else{"Read"},stamp.with_timezone(&tz).format("%b %-d, %Y · %-I:%M %p %Z")));
            }
            if daily.offline {ui.strong("Offline copy");retry=ui.button("Reconnect").clicked();}
            ui.menu_button("Offline & reminders",|ui|{
                ui.set_width(315.);
                ui.strong("Offline on this device");
                muted(ui,"Unlock to protect a draft with your OS vault. Nothing sends on reconnect. Cache only the latest successful view.");
                if !daily.unlocked(){
                    let label=if daily.pending.is_some() {"Save draft securely on this device"} else {"Unlock encrypted storage"};
                    if ui.button(label).clicked(){daily.problem=daily.unlock().err();}
                }else if daily.unlocked(){
                    if ui.checkbox(&mut daily.cache,"Save this view and subsequent reads").changed(){enable=daily.cache;}
                    restore=ui.button("Open last saved view").clicked();
                    if ui.button("Clear saved view").clicked(){
                        daily.cache=false;
                        daily.problem=daily.vault.as_ref().unwrap().clear(PAGE).err();
                        if daily.offline && daily.problem.is_none(){retry=true;}
                    }
                }
                if daily.pending.is_some(){
                        if daily.locked_draft {ui.label("Already submitted or interrupted. Check the provider before taking further action.");}
                        if ui.button("Discard saved draft").clicked(){daily.clear=true;}
                        if daily.clear && ui.button("Confirm discard").clicked(){daily.problem=daily.draft(None,false).err();daily.clear=false;}
                    }
                ui.separator();
                ui.strong("Display");
                ui.checkbox(&mut daily.contrast,"Higher contrast");
                ui.add(egui::Slider::new(&mut daily.zoom,90..=180).step_by(5.).suffix("%").text("Zoom"));
                muted(ui,"D Day · W Week · M Month · A Agenda · T Today · R Review selected event · ← → Navigate");
                ui.separator();
                ui.label("In-app reminders for events in this view");
                ui.add(egui::Slider::new(&mut daily.minutes,0..=60).text("min before · 0 off"));
                muted(ui,"Reminders appear while this view is open. Leave off if your provider already alerts you. Provider settings stay unchanged.");
                for (name,hours) in [("Quiet hours",&mut daily.quiet),("Working hours",&mut daily.work)]{
                    ui.horizontal(|ui|{
                        ui.label(name);
                        ui.add(egui::DragValue::new(&mut hours[0]).range(0..=23).suffix(":00"));
                        ui.label("to");
                        ui.add(egui::DragValue::new(&mut hours[1]).range(0..=24).suffix(":00"));
                    });
                }
            });
            if daily.pending.is_some() && !self.actions.active(){
                resume=ui.button(if daily.locked_draft {"View interrupted draft"} else {"Resume draft"}).clicked();
            }
        });
        if let Some(problem) = daily.problem {
            ui.colored_label(Color32::DARK_RED, problem);
        }
        if enable
            && let Some(t) = daily.checked
            && self.error.is_none()
            && !daily.offline
            && self.loaded
        {
            daily.save_page(&self.page, self.anchor, self.mode, tz, self.paired, t);
        }
        if restore && let Some(v) = &daily.vault {
            match v.read::<Snapshot>(PAGE) {
                Ok(Some(saved)) if saved.paired == self.paired => {
                    if saved.zone != tz {
                        daily.problem = Some(
                            "Switch to the original display time zone to open this saved view.",
                        );
                        return;
                    }
                    daily.snapshot = Some((saved.anchor, saved.mode, saved.zone));
                    daily.checked = Some(saved.checked);
                    daily.offline = true;
                    daily.problem = None;
                    self.page = saved.page;
                    self.anchor = saved.anchor;
                    self.mode = saved.mode;
                    self.paired = saved.paired;
                    self.requested.clear();
                    self.loaded = true;
                    self.error = None;
                    self.review = Default::default();
                    self.filter = None;
                }
                Ok(Some(_)) => daily.problem = Some(CORRUPT),
                Ok(None) => daily.problem = Some("No saved calendar view."),
                Err(e) => daily.problem = Some(e),
            }
        }
        if retry {
            daily.offline = false;
            daily.snapshot = None;
            daily.checked = None;
            self.page = Page::default();
            self.loaded = false;
            self.refresh();
        }
        if resume {
            self.resume_draft();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn account_changes_lock_the_previous_session() {
        let mut daily = Daily::default();
        let mut page = Page {
            owner_accounts: vec!["a@example.invalid".into()],
            ..Default::default()
        };
        daily.bind(&page, true, &[]);
        daily.pending = Some(json!("draft"));
        let profile = daily.profile.clone();
        page.owner_accounts[0] = "other@example.invalid".into();
        daily.bind(&page, true, &[]);
        assert_ne!(daily.profile, profile);
        assert!(daily.pending.is_none() && !daily.unlocked());
    }
    #[test]
    fn reminders_exclude_copies_and_quiet_hours() {
        let mut daily = Daily {
            minutes: 15,
            ..Default::default()
        };
        let mut event:Event=serde_json::from_value(json!({"calendar":"Team","id":"a","title":"Invented","start":"2027-03-16T09:15:00Z","end":"2027-03-16T09:45:00Z"})).unwrap();
        let at = Axis::new(example_date(), chrono_tz::UTC).at(540);
        assert!(daily.due(&event, at));
        event.standalone_copy = true;
        assert!(!daily.due(&event, at));
        event.standalone_copy = false;
        daily.quiet = [21, 10];
        assert!(!daily.due(&event, at));
    }
    #[test]
    fn display_options_round_trip_without_calendar_or_draft_data() {
        let dir = std::env::temp_dir().join(format!(
            "scs-settings-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let path = dir.join("settings.json");
        let d = Daily {
            minutes: 15,
            zoom: 155,
            contrast: true,
            pending: Some(json!({"secret":"private"})),
            ..Daily::default()
        };
        let p = d.preferences(Mode::Week);
        p.write(&path).unwrap();
        assert!(Preferences::read(&path) == Some(p));
        assert!(!fs::read_to_string(&path).unwrap().contains("private"));
        Preferences {
            zoom: u32::MAX,
            ..p
        }
        .write(&path)
        .unwrap();
        assert!(Preferences::read(&path).is_none());
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn unlock_with_pending_draft_cannot_replace_another_or_resubmit() {
        let root = std::env::temp_dir().join(format!(
            "scs-unlock-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap()
        ));
        fs::create_dir(&root).unwrap();
        let vault = || Vault {
            root: root.clone(),
            secret: Zeroizing::new(vec![5; 32]),
        };
        let mut first = Daily::default();
        first.draft(Some(json!({"title":"A"})), true).unwrap();
        first.attach(vault()).unwrap();
        let mut second = Daily::default();
        second.draft(Some(json!({"title":"B"})), false).unwrap();
        assert!(second.attach(vault()).is_err());
        assert!(!second.unlocked() && second.pending.unwrap()["title"] == "B");
        let mut next = Daily::default();
        next.attach(vault()).unwrap();
        assert!(next.locked_draft && next.pending.unwrap()["title"] == "A");
        vault().clear(DRAFT).unwrap();
        fs::remove_dir(root).unwrap();
    }
    #[test]
    fn authenticated_files_are_separate_and_tamper_evident() {
        let root = std::env::temp_dir().join(format!(
            "daily-test-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap()
        ));
        fs::create_dir(&root).unwrap();
        let v = Vault {
            root: root.clone(),
            secret: Zeroizing::new(vec![3; 32]),
        };
        let draft = json!({"title":"Invented private title","locked":true});
        v.save(DRAFT, &draft).unwrap();
        assert_eq!(v.read::<Value>(DRAFT).unwrap().unwrap(), draft);
        let mut bytes = fs::read(root.join(DRAFT)).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("Invented"));
        fs::write(root.join(PAGE), &bytes).unwrap();
        assert!(v.read::<Value>(PAGE).is_err());
        bytes[0] ^= 1;
        fs::write(root.join(DRAFT), bytes).unwrap();
        assert!(v.read::<Value>(DRAFT).is_err());
        v.clear(PAGE).unwrap();
        v.clear(DRAFT).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
