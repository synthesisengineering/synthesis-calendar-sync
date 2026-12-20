#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod agenda;
mod app;
mod client;
mod device_setup;
mod google_demo;
mod guest_picker;
mod health;
mod migration;
mod paired_settings;
mod projection;
mod retirement;
mod standalone;
#[cfg(all(target_os = "macos", feature = "mac-app-store"))]
mod store_runtime;
#[cfg(test)]
mod test_ui;
mod upgrade;
mod view;

use app::{Desktop, Outcome};
use client::Options;
use eframe::egui;
use std::process::ExitCode;

fn run() -> Result<(), String> {
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    #[cfg(all(target_os = "macos", feature = "mac-app-store"))]
    if args.len() == 1 && args[0] == "--verify-store" {
        return store_runtime::verify();
    }
    #[cfg(all(target_os = "macos", feature = "mac-app-store"))]
    if args.len() == 1 && args[0] == "--store-identity" {
        println!("{}", calendar_sync_providers::APP_ID);
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if args.len() == 1 && args[0] == "--check-review-sync" {
        println!("{}", agenda::check_review_sync()?);
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if args.len() == 1
        && args[0] == "--check-guest-registration"
        && std::env::current_exe().is_ok_and(|p| {
            p.file_name()
                .is_some_and(|n| n == "synthesis-calendar-sync-desktop")
        })
    {
        guest_picker::verify_registration()?;
        println!("Verified Google guest search registration without sign-in or contact lookup.");
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if args.len() == 1 && args[0] == "--check-owner-actions" {
        let installed = client::Client::installed(None)?;
        let result = installed.execute(
            client::words(&["owner-event"]),
            Some(zeroize::Zeroizing::new(
                r#"{"mode":"check-install"}"#.to_owned(),
            )),
        )?;
        if result["state"] != "ready" {
            return Err("The installed event editor could not verify its local files.".into());
        }
        println!("Verified owner actions without opening calendars.");
        return Ok(());
    }
    // A separately packaged sample opens straight into the offline view, with
    // no database or account discovery even on a configured machine.
    if std::env::current_exe().is_ok_and(|p| {
        p.file_stem()
            .is_some_and(|s| s == "synthesis-calendar-sync-google-demo")
    }) {
        args.splice(0..0, ["--view".into(), "google-demo".into()]);
    }
    let mut opts = Options::parse(args)?;
    let preview = matches!(opts.screenshot, Some(client::Capture::Sample(_)));
    // Own the isolated directory until every child has exited and rendering ends.
    let _profile = if preview {
        let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
        opts.data_dir = Some(dir.path().to_owned());
        Some(dir)
    } else {
        None
    };
    let check = opts.smoke_test || opts.screenshot.is_some();
    #[cfg(all(target_os = "macos", feature = "mac-app-store"))]
    let _schedule = if check
        || opts.data_dir.is_some()
        || matches!(
            opts.view,
            client::StartView::GoogleDemo | client::StartView::Assistant
        ) {
        None
    } else {
        Some(
            store_runtime::Scheduler::start(&client::Client::installed(None)?)
                .ok_or("Could not start the calendar timer. Check the app installation.")?,
        )
    };
    let verdict = Outcome::default();
    let worker_verdict = verdict.clone();
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/calendar-sync.png"))
        .map_err(|error| error.to_string())?;
    let native = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Synthesis Calendar")
            .with_active(!check)
            .with_app_id(calendar_sync_providers::APP_ID)
            .with_icon(icon)
            .with_inner_size(if preview {
                [1280., 800.]
            } else {
                [1270., 824.]
            })
            .with_min_inner_size([540., 440.]),
        ..Default::default()
    };
    eframe::run_native(
        "Synthesis Calendar",
        native,
        Box::new(move |cc| Ok(Box::new(Desktop::new(&cc.egui_ctx, opts, worker_verdict)))),
    )
    .map_err(|error| error.to_string())?;
    if check {
        verdict
            .lock()
            .map_err(|_| "Could not read the desktop check.")?
            .take()
            .ok_or("Window closed before its rendered sample check.")??;
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
