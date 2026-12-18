//! View preferences never change the account zone, event instants, or sync rules.
use super::*;
use chrono::{NaiveDateTime, TimeDelta, TimeZone, Utc};
use chrono_tz::Tz;

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Zones {
    pub primary: Option<Tz>,
    pub comparison: Option<Tz>,
}
impl Zones {
    pub fn system() -> Tz {
        iana_time_zone::get_timezone()
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(chrono_tz::UTC)
    }
    pub fn display(self, system: Tz) -> Tz {
        self.primary.unwrap_or(system)
    }
    fn path() -> Option<std::path::PathBuf> {
        directories::ProjectDirs::from("org", "Synthesis Work", "Calendar Sync")
            .map(|p| p.config_dir().join("calendar-zones.json"))
    }
    #[cfg(not(test))]
    pub fn read() -> Self {
        let data = Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .unwrap_or_default();
        Self {
            primary: data["display"].as_str().and_then(|s| s.parse().ok()),
            comparison: data["compare"].as_str().and_then(|s| s.parse().ok()),
        }
    }
    #[cfg(test)]
    pub fn read() -> Self {
        Self::default()
    }
    pub fn save(self) -> std::io::Result<()> {
        let path =
            Self::path().ok_or_else(|| std::io::Error::other("Missing preferences folder"))?;
        std::fs::create_dir_all(path.parent().expect("settings directory"))?;
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let prefs = json!({"display":self.primary.map(|z|z.name()),"compare":self.comparison.map(|z|z.name())});
        use std::io::Write;
        let mut output = std::fs::File::create_new(&tmp)?;
        output.write_all(prefs.to_string().as_bytes())?;
        output.sync_all()?;
        drop(output);
        std::fs::rename(tmp, path)
    }
}

pub(super) fn instant(raw: &str, tz: Tz) -> Option<DateTime<Tz>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|t| t.with_timezone(&tz))
}
pub(super) fn title(zone: Tz) -> String {
    zone.name()
        .rsplit('/')
        .next()
        .unwrap_or(zone.name())
        .replace('_', " ")
}
pub(super) fn wall(dt: NaiveDateTime, zone: Tz) -> Result<DateTime<Tz>, &'static str> {
    match zone.from_local_datetime(&dt) {
        chrono::LocalResult::Single(t) => Ok(t),
        chrono::LocalResult::None => Err("The clocks skip this time. Choose a different time."),
        chrono::LocalResult::Ambiguous(..) => {
            Err("The clocks repeat this time. Choose an unambiguous time before saving.")
        }
    }
}

// Align using elapsed minutes, including both instances of a repeated hour.
// Some zones skip local midnight or even a complete calendar date.
pub(super) fn boundary(day: NaiveDate, tz: Tz) -> DateTime<Tz> {
    let midnight = day.and_hms_opt(0, 0, 0).expect("valid midnight");
    (0..=1440)
        .find_map(|m| {
            tz.from_local_datetime(&(midnight + TimeDelta::minutes(m)))
                .earliest()
        })
        .expect("a start of day within 24 hours")
}
#[derive(Clone, Copy)]
pub(super) struct Axis {
    pub date: NaiveDate,
    pub start: DateTime<Tz>,
    pub end: DateTime<Tz>,
}
impl Axis {
    pub fn new(date: NaiveDate, tz: Tz) -> Self {
        Self {
            date,
            start: boundary(date, tz),
            end: boundary(date + Days::new(1), tz),
        }
    }
    pub fn at(self, m: u32) -> DateTime<Tz> {
        self.start + TimeDelta::minutes(i64::from(m))
    }
    pub fn minutes(self) -> u32 {
        (self.end - self.start).num_minutes() as u32
    }
    pub fn bounds(self, e: &Event) -> Option<(u32, u32)> {
        if e.all_day {
            let a = e.start.parse::<NaiveDate>().ok()?;
            let b = e.end.parse::<NaiveDate>().ok()?;
            return (a <= self.date && self.date < b).then_some((0, self.minutes()));
        }
        let start = instant(&e.start, self.start.timezone())?.max(self.start);
        let end = instant(&e.end, self.start.timezone())?.min(self.end);
        if end <= start {
            return None;
        }
        Some((
            (start - self.start).num_minutes() as u32,
            ((end - self.start).num_seconds() + 59) as u32 / 60,
        ))
    }
}

pub(super) fn read_dates(
    first: NaiveDate,
    count: u64,
    display: Tz,
    source: Tz,
    window: Option<NaiveDate>,
) -> (NaiveDate, u64) {
    // Include both the instant interval and the floating calendar dates.
    let after = first + Days::new(count);
    let mut a = boundary(first, display)
        .with_timezone(&source)
        .date_naive()
        .min(first);
    let mut b = (boundary(after, display) - TimeDelta::seconds(1))
        .with_timezone(&source)
        .date_naive()
        .max(after - Days::new(1));
    if let Some(today) = window {
        let last = today + Days::new(29);
        a = a.clamp(today, last);
        b = b.clamp(today, last);
    }
    (a, (b - a).num_days() as u64 + 1)
}

pub(super) fn picker(
    ui: &mut Ui,
    search: &mut String,
    selected: Option<Tz>,
    reset: &str,
    now: DateTime<Utc>,
) -> Option<Option<Tz>> {
    let mut result = None;
    ui.set_width(285.);
    ui.add(
        egui::TextEdit::singleline(search)
            .hint_text("Search city or time zone")
            .desired_width(f32::INFINITY),
    );
    if !reset.is_empty() && ui.selectable_label(selected.is_none(), reset).clicked() {
        result = Some(None);
    }
    let q = search.trim().replace(' ', "_").to_ascii_lowercase();
    egui::ScrollArea::vertical()
        .max_height(246.)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let mut n = 0;
            let preferred = [chrono_tz::UTC, Zones::system()];
            let mut shown = std::collections::HashSet::new();
            for z in preferred.into_iter().chain(chrono_tz::TZ_VARIANTS) {
                if !shown.insert(z) {
                    continue;
                }
                let name = z.name();
                if !q.is_empty() && !name.to_ascii_lowercase().contains(&q) {
                    continue;
                }
                let here = now.with_timezone(&z);
                let text = format!("{}  ·  {}", name.replace('_', " "), here.format("%H:%M"));
                if ui
                    .selectable_label(Some(z) == selected, text)
                    .on_hover_text(here.format("%a, %b %-d   %Z   UTC%:z").to_string())
                    .clicked()
                {
                    result = Some(Some(z));
                }
                n += 1;
            }
            if n == 0 {
                muted(ui, "No match. Try a city like London.");
            }
        });
    if result.is_some() {
        search.clear();
        ui.close();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono_tz::{
        America::{Los_Angeles as LA, New_York as NY},
        Asia::Kathmandu,
        Europe::London,
    };

    fn meeting(a: &str, b: &str, day: bool) -> Event {
        serde_json::from_value(
            json!({"calendar":"studio","title":"Piano","start":a,"end":b,"all_day":day,"id":"one"}),
        )
        .unwrap()
    }

    #[test]
    fn short_and_long_days_keep_distinct_instant_positions() {
        let spring = Axis::new("2027-03-14".parse().unwrap(), NY);
        assert_eq!(spring.minutes(), 1380);
        assert_eq!(spring.at(120).hour(), 3);
        let fall = Axis::new("2027-11-07".parse().unwrap(), NY);
        assert_eq!(fall.minutes(), 1500);
        assert_eq!(fall.at(90).time(), fall.at(150).time());
        assert_ne!(fall.at(90).offset(), fall.at(150).offset());
        let e = meeting(
            "2027-11-07T01:30:00-04:00",
            "2027-11-07T01:30:00-05:00",
            false,
        );
        assert_eq!(fall.bounds(&e), Some((90, 150)));
        assert!(wall(fall.at(90).naive_local(), NY).is_err());
        assert!(wall(spring.date.and_hms_opt(2, 30, 0).unwrap(), NY).is_err());
    }

    #[test]
    fn reads_include_all_day_dates_adjacent_midnights_and_limit() {
        let start = example_date();
        assert_eq!(read_dates(start, 1, LA, NY, None), (start, 2));
        assert_eq!(
            read_dates(start, 1, London, NY, None),
            (start - Days::new(1), 2)
        );
        assert_eq!(read_dates(start, 1, Kathmandu, NY, Some(start)), (start, 1));
        assert_eq!(
            read_dates(start + Days::new(29), 1, LA, NY, Some(start)),
            (start + Days::new(29), 1)
        );
        let e = meeting("2027-03-17T03:45:00Z", "2027-03-17T04:15:00Z", false);
        assert_eq!(Axis::new(start, NY).bounds(&e), Some((1425, 1440)));
        assert_eq!(
            Axis::new(start + Days::new(1), NY).bounds(&e),
            Some((0, 15))
        );
        assert_eq!(Axis::new(start, LA).bounds(&e), Some((1245, 1275)));
        assert_eq!(Axis::new(start, Kathmandu).bounds(&e), None);
        let all = meeting("2027-03-16", "2027-03-17", true);
        for tz in [LA, NY, Kathmandu] {
            assert_eq!(Axis::new(start, tz).bounds(&all), Some((0, 1440)));
        }
    }
}
