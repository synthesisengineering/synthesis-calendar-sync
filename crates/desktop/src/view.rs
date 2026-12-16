use chrono::{DateTime, Local, NaiveDate};
use eframe::egui::{self, Color32, FontId, Frame, Margin, RichText, Stroke, Ui};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;

pub const INK: Color32 = Color32::from_rgb(31, 51, 46);
pub const MUTED: Color32 = Color32::from_rgb(82, 103, 94);
pub const PINE: Color32 = Color32::from_rgb(25, 74, 61);
pub const EDGE: Color32 = Color32::from_rgb(204, 218, 208);
pub const PAPER: Color32 = Color32::from_rgb(247, 249, 245);
pub const WASH: Color32 = Color32::from_rgb(233, 241, 233);

pub fn style(ctx: &egui::Context) {
    let mut s = egui::Style {
        visuals: egui::Visuals::light(),
        ..(*ctx.style()).clone()
    };
    s.visuals.override_text_color = Some(INK);
    s.visuals.panel_fill = PAPER;
    s.visuals.window_fill = Color32::WHITE;
    s.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, EDGE);
    s.visuals.widgets.inactive.weak_bg_fill = Color32::WHITE;
    s.visuals.widgets.hovered.weak_bg_fill = WASH;
    s.visuals.selection.stroke = Stroke::new(1.0_f32, PINE);
    s.spacing.item_spacing = egui::vec2(10., 8.);
    s.spacing.interact_size.y = 32.;
    s.spacing.button_padding = egui::vec2(12., 6.);
    s.text_styles
        .insert(egui::TextStyle::Body, FontId::proportional(15.0));
    s.text_styles
        .insert(egui::TextStyle::Button, FontId::proportional(14.0));
    s.text_styles
        .insert(egui::TextStyle::Heading, FontId::proportional(32.0));
    ctx.set_style(s);
}

pub fn card() -> Frame {
    Frame::new()
        .fill(Color32::WHITE)
        .stroke(Stroke::new(1.0_f32, EDGE))
        .corner_radius(10)
        .inner_margin(Margin::same(16))
}

pub fn muted(ui: &mut Ui, text: impl Into<String>) {
    ui.label(RichText::new(text).color(MUTED));
}

pub fn input(ui: &mut Ui, label: &str, value: &mut String, hint: &str, secret: bool) {
    let id = ui.label(label).id;
    ui.add(
        egui::TextEdit::singleline(value)
            .password(secret)
            .hint_text(hint)
            .desired_width(350.),
    )
    .labelled_by(id);
}

pub fn title(ui: &mut Ui, text: &str, hint: &str) {
    ui.heading(RichText::new(text).size(34.).strong());
    muted(ui, hint);
    ui.add_space(8.);
}

pub fn primary(ui: &mut Ui, text: &str, enabled: bool) -> bool {
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).color(Color32::WHITE).strong()).fill(PINE),
    )
    .clicked()
}

#[derive(Clone, Default, Deserialize)]
pub struct Slot {
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub destination: String,
    #[serde(default)]
    pub start: String,
    #[serde(default)]
    pub end: String,
    pub title: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub all_day: bool,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub source_ref: String,
}

pub fn slots(v: &Value) -> Result<Vec<Slot>, String> {
    serde_json::from_value(
        v.get("rows")
            .cloned()
            .ok_or("Calendar Sync did not return any preview data.")?,
    )
    .map_err(|_| {
        "The desktop and command use different preview formats. Reinstall their matching versions."
            .into()
    })
}

pub fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}
pub fn field<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}
pub fn human(value: &str) -> String {
    value
        .replace(['_', '-'], " ")
        .split_whitespace()
        .map(|word| {
            let mut chars = word.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().chain(chars).collect::<String>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn clock(text: &str) -> String {
    if let Ok(stamp) = DateTime::parse_from_rfc3339(text) {
        return stamp.with_timezone(&Local).format("%H:%M").to_string();
    }
    if let Ok(day) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        return day.format("%b %-d").to_string();
    }
    text.to_owned()
}

pub fn local_stamp(value: &str) -> String {
    DateTime::parse_from_rfc3339(value)
        .map(|date| {
            date.with_timezone(&Local)
                .format("%b %-d, %Y · %H:%M")
                .to_string()
        })
        .or_else(|_| {
            NaiveDate::parse_from_str(value, "%Y-%m-%d")
                .map(|day| day.format("%b %-d, %Y").to_string())
        })
        .unwrap_or_else(|_| value.to_owned())
}
fn date_line(first: &Slot) -> Option<String> {
    DateTime::parse_from_rfc3339(&first.start).ok().map(|dt| {
        let local = dt.with_timezone(&Local);
        format!(
            "{} · local time (UTC{})",
            local.format("%A, %B %-d, %Y"),
            local.format("%:z")
        )
    })
}

pub fn calendar_name(raw: &str) -> String {
    if let Some((account, calendar)) = raw.split_once(" / ") {
        return format!("{account} · {calendar}");
    }
    raw.split_once('/')
        .map(|(account, calendar)| {
            format!(
                "{} · {}",
                if account == "icloud" {
                    "iCloud".to_owned()
                } else {
                    human(account)
                },
                human(calendar)
            )
        })
        .unwrap_or_else(|| raw.to_owned())
}

fn interval(row: &Slot) -> String {
    if row.all_day
        && let (Ok(a), Ok(b)) = (
            NaiveDate::parse_from_str(&row.start, "%Y-%m-%d"),
            NaiveDate::parse_from_str(&row.end, "%Y-%m-%d"),
        )
    {
        let last = b.pred_opt().unwrap_or(a);
        return if last <= a {
            "All day".into()
        } else {
            format!("{}–{} · all day", a.format("%b %-d"), last.format("%b %-d"))
        };
    }
    if let (Ok(a), Ok(b)) = (
        DateTime::parse_from_rfc3339(&row.start),
        DateTime::parse_from_rfc3339(&row.end),
    ) {
        let a = a.with_timezone(&Local);
        let b = b.with_timezone(&Local);
        if a.date_naive() != b.date_naive() {
            return format!(
                "{} – {}",
                a.format("%b %-d %H:%M"),
                b.format("%b %-d %H:%M")
            );
        }
    }
    format!("{}–{}", clock(&row.start), clock(&row.end))
}

pub fn dated_interval(row: &Slot) -> String {
    format!(
        "{} · {}",
        date_line(row).unwrap_or_else(|| row.start.clone()),
        interval(row)
    )
}

pub fn schedule(
    ui: &mut Ui,
    data: &[Slot],
    destination: &mut String,
    selection: &str,
    owner_details: bool,
) {
    if data.is_empty() {
        card().show(ui, |ui| {
            muted(ui, "There are no incoming busy blocks in this window.")
        });
        return;
    }
    let targets: BTreeSet<_> = data.iter().map(|row| row.destination.as_str()).collect();
    if !targets.contains(destination.as_str()) {
        *destination = data
            .iter()
            .find(|row| row.title.to_lowercase().contains("book over"))
            .unwrap_or(&data[0])
            .destination
            .clone();
    }
    ui.horizontal_wrapped(|ui| {
        ui.strong("Destination calendar");
        egui::ComboBox::from_id_salt(("destination", selection))
            .width(230.)
            .selected_text(calendar_name(destination))
            .show_ui(ui, |ui| {
                for target in targets {
                    ui.selectable_value(destination, target.to_owned(), calendar_name(target));
                }
            });
    });
    let mut rows: Vec<_> = data
        .iter()
        .filter(|row| row.destination == *destination)
        .collect();
    rows.sort_by_key(|row| (&row.start, &row.end, &row.title));
    ui.add_space(4.);
    egui::Frame::new()
        .fill(Color32::WHITE)
        .stroke(Stroke::new(1.0_f32, EDGE))
        .corner_radius(10)
        .inner_margin(Margin::symmetric(16, 8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let mut previous = String::new();
            for (i, row) in rows.iter().enumerate() {
                if i > 0 {
                    ui.separator();
                }
                let day = date_line(row).unwrap_or_else(|| row.start.clone());
                if day != previous {
                    muted(ui, &day);
                    previous = day;
                }
                ui.add_space(3.);
                ui.horizontal_wrapped(|ui| {
                    ui.add_sized(
                        [107., 25.],
                        egui::Label::new(RichText::new(interval(row)).strong()),
                    );
                    let title_lower = row.title.to_lowercase();
                    let (background, color) = if title_lower.contains("book over") {
                        (
                            Color32::from_rgb(222, 241, 226),
                            Color32::from_rgb(24, 87, 60),
                        )
                    } else if title_lower.contains("ask") {
                        (
                            Color32::from_rgb(248, 237, 214),
                            Color32::from_rgb(104, 65, 21),
                        )
                    } else {
                        (
                            Color32::from_rgb(235, 239, 239),
                            Color32::from_rgb(53, 74, 76),
                        )
                    };
                    Frame::new()
                        .fill(background)
                        .inner_margin(Margin::symmetric(9, 4))
                        .corner_radius(4)
                        .show(ui, |ui| {
                            ui.label(RichText::new(&row.title).color(color).strong());
                        });
                });
                if owner_details {
                    let detail = [
                        calendar_name(&row.source),
                        human(&row.action),
                        row.status.clone(),
                    ]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ");
                    ui.label(RichText::new(detail).small().color(MUTED));
                }
                ui.add_space(3.);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_requires_actual_rows_and_preserves_allowed_title() {
        assert!(slots(&serde_json::json!({"status":"ready"})).is_err());
        assert_eq!(slots(&serde_json::json!({"rows":[{"title":"Busy","source":"Studio","destination":"Desk"}]})).unwrap()[0].title,"Busy");
    }
    #[test]
    fn all_day_dates_stay_dates() {
        assert_eq!(clock("2027-03-16"), "Mar 16");
    }
}
