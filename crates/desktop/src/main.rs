#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod agenda;
mod app;
mod client;
mod device_setup;
mod migration;
mod retirement;
#[cfg(test)]
mod test_ui;
mod view;

use app::{Desktop, Outcome};
use client::Options;
use eframe::egui;
use std::process::ExitCode;

fn run() -> Result<(), String> {
    let opts = Options::parse(std::env::args_os().skip(1))?;
    let check = opts.smoke_test || opts.screenshot.is_some();
    let verdict = Outcome::default();
    let worker_verdict = verdict.clone();
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/calendar-sync.png"))
        .map_err(|error| error.to_string())?;
    let native = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Synthesis Calendar Sync")
            .with_app_id("org.synthesiswork.CalendarSync")
            .with_icon(icon)
            .with_inner_size([980., 740.])
            .with_min_inner_size([540., 440.]),
        ..Default::default()
    };
    eframe::run_native(
        "Synthesis Calendar Sync",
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
