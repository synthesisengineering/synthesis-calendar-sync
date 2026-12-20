//! Refresh only the Review model. Do not reload a page, switch tabs, touch a
//! composer, or give a display preference authority to change an appointment.
use super::{
    Agenda, Duration, Inbox, Instant, Job, Worker, egui, field, fingerprint, profile_path,
    store::{State, Store},
    words,
};
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[derive(Default)]
pub(super) struct Updates {
    pub(super) store: Option<Store>,
    pub(super) import: bool,
    pub(super) publish_check: bool,
    pub(super) read_failed: bool,
    local_failed: bool,
    checks: Option<[u64; 2]>,
    needs_read: bool,
    poll: Option<Instant>,
    sent: Option<Instant>,
    result: Option<Receiver<(Check, chrono::DateTime<chrono::Local>)>>,
    state: Check,
    last_match: Option<chrono::DateTime<chrono::Local>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Check {
    #[default]
    Checking,
    Matched,
    Pending,
    OtherWindow,
    Downloading,
    Offline,
    Unverified,
}

impl Check {
    fn from_result(result: anyhow::Result<bool>) -> Self {
        match result {
            Ok(true) => Self::Matched,
            Ok(false) => Self::Pending,
            Err(err)
                if matches!(
                    err.downcast_ref::<std::fs::TryLockError>(),
                    Some(std::fs::TryLockError::WouldBlock)
                ) =>
            {
                Self::OtherWindow
            }
            Err(err) => match err
                .downcast_ref::<std::io::Error>()
                .map(std::io::Error::kind)
            {
                Some(std::io::ErrorKind::WouldBlock) => Self::Downloading,
                Some(
                    std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::NotConnected
                    | std::io::ErrorKind::TimedOut,
                ) => Self::Offline,
                _ => Self::Unverified,
            },
        }
    }
}

impl Updates {
    pub(super) fn status(&self, paired: bool) -> Option<&'static str> {
        if self.local_failed {
            return Some("Review storage unavailable. Check access to this Mac’s files.");
        }
        if self.read_failed {
            return Some(
                "Couldn’t verify the latest calendar results. Check your connection and retry.",
            );
        }
        if !paired {
            return None;
        }
        if self.result.is_some()
            && self
                .sent
                .is_some_and(|at| at.elapsed() >= Duration::from_secs(8))
        {
            return Some("Waiting for iCloud Drive. Your choices stay on this Mac.");
        }
        Some(match self.state {
            Check::Checking => "Checking Review choices in iCloud Drive…",
            Check::Matched => "Review choices match the other Mac’s latest copy",
            Check::Pending => "Saved on this Mac · waiting for the other Mac",
            Check::OtherWindow => {
                "Another window is checking Review. This window will update automatically."
            }
            Check::Downloading => "Downloading Review choices from iCloud Drive…",
            Check::Offline => {
                "iCloud Drive is unavailable. Saved choices will sync when it reconnects."
            }
            Check::Unverified => {
                "Couldn’t verify the encrypted Review copy. Your local choices are safe. Check iCloud Drive and pairing."
            }
        })
    }

    pub(super) fn changed(&mut self) {
        self.sent = None;
        self.state = Check::Pending;
    }

    fn check_again(&mut self) {
        if self.result.is_none() {
            self.poll = None;
            self.sent = None;
            self.state = Check::Checking;
        }
    }

    fn exchange(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.result {
            let (outcome, checked) = match rx.try_recv() {
                Ok(check) => check,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => (Check::Unverified, chrono::Local::now()),
            };
            self.result = None;
            // A local edit invalidates an outstanding result, even a failure.
            if self.sent.is_some() {
                self.state = outcome;
                if outcome == Check::Matched {
                    self.last_match = Some(checked);
                }
            }
        }
        // Stagger a second window instead of retrying in lockstep with the first.
        let interval = if self.state == Check::OtherWindow {
            1
        } else {
            4
        };
        if self
            .sent
            .is_some_and(|at| at.elapsed() < Duration::from_secs(interval))
        {
            return;
        }
        let Some(store) = self.store.clone() else {
            return;
        };
        self.sent = Some(Instant::now());
        let (send, rx) = mpsc::sync_channel(1);
        self.result = Some(rx);
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("calendar-review-exchange".into())
            .spawn(move || {
                let outcome = Check::from_result(store.exchange());
                let _ = send.send((outcome, chrono::Local::now()));
                ctx.request_repaint();
            });
    }
}

impl Inbox {
    pub(super) fn apply_choices(&mut self, state: State) {
        if let Some(old) = self.updates.checks.replace(state.checks)
            && old != state.checks
        {
            self.updates.needs_read = true;
            self.updates.changed();
        }
        let choices = state.choices();
        if self.preferences == choices {
            return;
        }
        let changed = |row: &serde_json::Value| {
            let id = fingerprint(row);
            self.preferences.get(&id) != choices.get(&id)
        };
        for row in self.rows.iter().filter(|r| changed(r)) {
            let id = field(row, "id");
            if id == self.selected {
                self.selected.clear();
                self.preview = None;
            }
            if self.selection.remove(id) {
                self.bulk = None;
            }
        }
        self.preferences = choices;
        self.updates.changed();
    }

    pub(super) fn refresh_local(&mut self) -> anyhow::Result<()> {
        if self.updates.store.is_none() {
            anyhow::ensure!(
                !cfg!(test) && !calendar_sync_providers::BUILD_MODE.disposable_calendars()
            );
            let root = profile_path().ok_or_else(|| anyhow::anyhow!("Missing storage"))?;
            self.updates.store = Some(Store::open(root, self.paired)?);
            self.updates.import = true;
        }
        let Some(store) = &self.updates.store else {
            return Ok(());
        };
        let mut state = if self.updates.import {
            let rows = self.rows.iter().map(fingerprint).collect();
            let s = store.import(&rows)?;
            self.updates.import = false;
            s
        } else {
            store.read()?
        };
        if self.updates.publish_check {
            state = store.notify()?;
            self.updates.publish_check = false;
            self.updates.changed();
        }
        self.apply_choices(state);
        Ok(())
    }
}

impl Agenda {
    pub(crate) fn review_health(&mut self, ui: &mut egui::Ui) {
        use crate::view::{card, muted};
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.heading("Review choices");
            if self.sample
                || self.review.sample
                || !self.loaded
                || !self.paired
                || !self.review.paired
            {
                muted(ui, "Open the paired calendar to check Review on this Mac.");
                return;
            }
            let zone = self.display_zone();
            let count = self.review.preferences.len();
            let updates = &mut self.review.updates;
            ui.horizontal_wrapped(|ui| {
                if let Some(message) = updates.status(true) {
                    ui.label(message);
                }
                if ui
                    .add_enabled(
                        updates.result.is_none(),
                        egui::Button::new("Check Review again"),
                    )
                    .on_hover_text("Compare encrypted choices without running calendar sync.")
                    .clicked()
                {
                    updates.check_again();
                    ui.ctx().request_repaint();
                }
            });
            if updates.store.is_some() && !updates.local_failed {
                let noun = if count == 1 { "choice" } else { "choices" };
                let mut detail = format!("{count} saved {noun} on this Mac");
                if let Some(checked) = updates.last_match {
                    detail.push_str(&format!(
                        " · Last match {}",
                        checked
                            .with_timezone(&zone)
                            .format("%b %-d, %-I:%M:%S %p %Z")
                    ));
                }
                muted(ui, detail);
            }
            muted(
                ui,
                "Your saved display choices update open windows without changing calendar events.",
            );
        });
    }

    pub(crate) fn tick_review(&mut self, ctx: &egui::Context, worker: &mut Worker) {
        if self.sample || self.review.sample || !self.loaded || self.paired != self.review.paired {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(750));
        let updates = &self.review.updates;
        if !updates.import
            && !updates.publish_check
            && updates
                .poll
                .is_some_and(|t| t.elapsed() < Duration::from_millis(500))
        {
            return;
        }
        self.review.updates.poll = Some(Instant::now());
        self.review.updates.local_failed = self.review.refresh_local().is_err();
        let updates = &mut self.review.updates;
        if self.paired && !updates.local_failed {
            updates.exchange(ctx);
        }
        if self.paired
            && updates.needs_read
            && !self.daily.offline
            && self.error.is_none()
            && !worker.pending.keys().any(|j| {
                matches!(
                    j,
                    Job::PairedReview(_) | Job::PairedSettings | Job::Agenda(_)
                )
            })
        {
            updates.needs_read = false;
            worker.start(
                ctx,
                Job::PairedReview("sync-read".into()),
                "Updating Review",
                words(&["paired-settings", "review"]),
                None,
            );
        }
    }
}
