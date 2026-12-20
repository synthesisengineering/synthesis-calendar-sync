//! The owner’s calendar. Optional offline storage is local and encrypted.
use super::*;
#[path = "time_grid.rs"]
mod time_grid;
use egui::{Align, Button, Frame, Layout, Margin, ScrollArea, UiBuilder, pos2, vec2};
use view::{EDGE, INK, MUTED, PAPER, PINE, WASH};
const WHITE: Color32 = Color32::WHITE;
type Key = (String, String);

#[derive(Clone, Default, Deserialize, serde::Serialize)]
#[serde(default)]
pub(super) struct Details {
    pub(super) control: Option<owner_editor::Control>,
    organizer: String,
    pub(super) guests: Vec<Guest>,
    pub(super) notes: String,
    links: Vec<String>,
    files: Vec<Attachment>,
    conference: String,
    pub(super) repeating: bool,
    zone: String,
}

#[derive(Clone, Default, Deserialize, serde::Serialize)]
#[serde(default)]
pub(super) struct Guest {
    name: String,
    pub(super) email: String,
    response: String,
    pub(super) owner: bool,
    organizer: bool,
    optional: bool,
    room: bool,
    comment: String,
    additional: u32,
}

#[derive(Clone, Default, Deserialize, serde::Serialize)]
#[serde(default)]
struct Attachment {
    name: String,
    kind: String,
    url: Option<String>,
}

pub(super) fn example_guests(items: &mut [Event]) {
    // This fixture is applied only to explicitly invented calendars.
    if let Some(e) = items
        .iter_mut()
        .find(|e| !e.standalone_copy && e.title == "School band instrument fitting")
    {
        e.location = Some("Music room · West entrance".into());
        e.details=Some(Details{
            organizer:"Maya Chen".into(),
            guests:[("Maya Chen","accepted"),("Alex Morgan","accepted"),("Jordan Reyes","tentative"),("Sam Li","needsAction")].into_iter().enumerate().map(|(i,(name,reply))|Guest {
                name:name.into(),organizer:i==0,owner:i==1,
                email:format!("{}@example.org",name.to_lowercase().replace(' ',".")),response:reply.into(),..Default::default()
            }).collect(),
            notes:"Bring the instrument case and the signed permission form. We’ll try two sizes before choosing one.".into(),
            files:vec![Attachment{name:"Instrument guide.pdf".into(),kind:"application/pdf".into(),url:None}],
            ..Default::default()
        });
    }
}

#[derive(Default)]
pub(super) struct Navigation {
    month: Option<NaiveDate>,
    pub(super) query: String,
    pub(super) jump: bool,
    compact_open: bool,
    pub(super) tools: bool,
    search_focus: bool,
    zone_query: [String; 2],
    zone_save_error: bool,
    date_query: String,
    grid_shown: Option<(NaiveDate, u8, Tz)>,
}

pub(super) fn month_range(day: NaiveDate) -> (NaiveDate, u64) {
    let first = day.with_day(1).unwrap();
    let start = first - Days::new(first.weekday().num_days_from_monday().into());
    let next = first + chrono::Months::new(1);
    (start, ((next - start).num_days() as u64).div_ceil(7) * 7)
}
fn key(e: &Event) -> Key {
    (e.calendar.clone(), e.id.clone())
}

fn palette(i: usize) -> (Color32, Color32) {
    const COLORS: [([u8; 3], [u8; 3]); 6] = [
        ([234, 241, 255], [52, 96, 184]),
        ([241, 235, 255], [116, 73, 172]),
        ([225, 245, 239], [10, 118, 93]),
        ([255, 239, 225], [169, 85, 24]),
        ([255, 234, 241], [183, 58, 100]),
        ([227, 244, 253], [24, 110, 145]),
    ];
    let (a, b) = COLORS[i % COLORS.len()];
    let rgb = |[r, g, b]: [u8; 3]| Color32::from_rgb(r, g, b);
    (rgb(a), rgb(b))
}

fn clipped(ui: &mut Ui, label: impl Into<RichText>) {
    ui.add(egui::Label::new(label.into()).truncate());
}

fn small(ui: &mut Ui, s: impl Into<String>) {
    ui.label(RichText::new(s).size(13.).color(MUTED));
}
fn section(ui: &mut Ui, s: impl Into<String>) {
    ui.add_space(5.);
    ui.label(
        RichText::new(s)
            .size(14.)
            .family(view::semibold())
            .color(INK),
    );
}
fn divider(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.), Sense::hover());
    ui.painter().rect_filled(r, 0., EDGE);
}
fn dot(ui: &mut Ui, color: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(10., 12.), Sense::hover());
    ui.painter().circle_filled(r.center(), 4.2, color);
}
fn label(raw: &str) -> String {
    if raw.contains('/') {
        return view::calendar_name(raw);
    }
    if let Some((_, host)) = raw.rsplit_once('@') {
        let first = host.split('.').next().unwrap_or(host);
        let mut chars = first.chars();
        if let Some(c) = chars.next() {
            return format!("{}{}", c.to_uppercase(), chars.as_str());
        }
    }
    raw.to_owned()
}

fn sub(ui: &mut Ui, rect: Rect, id: impl std::hash::Hash, fill: Color32, margin: Vec2) -> Ui {
    ui.painter().rect_filled(rect, 0., fill);
    let area = rect.shrink2(margin);
    let mut child = ui.new_child(
        UiBuilder::new()
            .id_salt(id)
            .max_rect(area)
            .layout(Layout::top_down(Align::Min)),
    );
    child.set_clip_rect(ui.clip_rect().intersect(rect));
    child
}
fn chip(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) {
    Frame::new()
        .fill(bg)
        .inner_margin(Margin::symmetric(7, 3))
        .corner_radius(6)
        .show(ui, |ui| {
            ui.label(
                RichText::new(text)
                    .color(fg)
                    .size(12.)
                    .family(view::semibold()),
            );
        });
}
fn status(r: &str) -> (&'static str, Color32, Color32) {
    let (label, i) = match r {
        "accepted" => ("Going", 2),
        "declined" => ("Declined", 4),
        "tentative" => ("Maybe", 3),
        "needsAction" => ("Awaiting reply", 0),
        _ => return ("Unknown", MUTED, PAPER),
    };
    let (bg, fg) = palette(i);
    (label, fg, bg)
}
fn interval_in(start: &str, end: &str, all_day: bool, tz: Tz) -> String {
    if all_day {
        return range_label(start, end, true);
    }
    if let (Some(a), Some(b)) = (zones::instant(start, tz), zones::instant(end, tz)) {
        let from = if a.offset() == b.offset() {
            a.format("%a, %b %-d   ·   %-I:%M %p")
        } else {
            a.format("%a, %b %-d   ·   %-I:%M %p %Z")
        };
        let to = if a.date_naive() == b.date_naive() {
            b.format("%-I:%M %p %Z")
        } else {
            b.format("%a, %b %-d   ·   %-I:%M %p %Z")
        };
        return format!("{from} – {to}");
    }
    "Time unavailable".into()
}
fn when(e: &Event, tz: Tz) -> String {
    interval_in(&e.start, &e.end, e.all_day, tz)
}
fn duration(mins: u32) -> String {
    match (mins / 60, mins % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} hr"),
        (h, m) => format!("{h}h {m}m"),
    }
}
fn matches_query(e: &Event, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    let has = |s: &str| s.to_lowercase().contains(&q);
    q.is_empty()
        || has(&e.title)
        || has(&e.calendar)
        || e.location.as_deref().is_some_and(has)
        || (!e.standalone_copy
            && (e.organizer.as_deref().is_some_and(has)
                || e.details.as_ref().is_some_and(|d| {
                    has(&d.notes)
                        || has(&d.organizer)
                        || d.guests.iter().any(|g| has(&g.name) || has(&g.email))
                        || d.files.iter().any(|f| has(&f.name))
                })))
}

pub(super) fn mini_month(
    ui: &mut Ui,
    anchor: NaiveDate,
    month: &mut Option<NaiveDate>,
    paired: bool,
    today: NaiveDate,
) -> Option<NaiveDate> {
    let first = month.unwrap_or(anchor).with_day(1)?;
    let latest = today + Days::new(29);
    let mut picked = None;
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(first.format("%B %Y").to_string())
                .family(view::semibold())
                .size(15.),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 3.;
            if ui
                .add_enabled(
                    !paired || (first.year(), first.month()) < (latest.year(), latest.month()),
                    Button::new("›").min_size(vec2(22., 24.)).frame(false),
                )
                .on_hover_text("Next month")
                .clicked()
            {
                *month = first.checked_add_months(chrono::Months::new(1));
            }
            if ui
                .add_enabled(
                    !paired || (first.year(), first.month()) > (today.year(), today.month()),
                    Button::new("‹").min_size(vec2(22., 24.)).frame(false),
                )
                .on_hover_text("Previous month")
                .clicked()
            {
                *month = first.checked_sub_months(chrono::Months::new(1));
            }
        });
    });
    let cell = (ui.available_width() / 7.).floor();
    let (bounds, _) = ui.allocate_exact_size(vec2(cell * 7., cell * 7.), Sense::hover());
    let begin = first - Days::new(first.weekday().num_days_from_sunday().into());
    for (i, s) in ["S", "M", "T", "W", "T", "F", "S"].iter().enumerate() {
        ui.painter().text(
            bounds.min + vec2(cell * (i as f32 + 0.5), cell / 2.),
            Align2::CENTER_CENTER,
            s,
            FontId::proportional(11.),
            MUTED,
        );
    }
    for i in 0..42 {
        let d = begin + Days::new(i);
        let center =
            bounds.min + vec2(cell * ((i % 7) as f32 + 0.5), cell * ((i / 7) as f32 + 1.5));
        let r = Rect::from_center_size(center, Vec2::splat(cell - 1.));
        let active = !paired || (today..=latest).contains(&d);
        let hit = ui.interact(
            r,
            ui.id().with(d),
            if active {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        hit.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Button,
                active,
                d.format("%A %B %-d, %Y").to_string(),
            )
        });
        if active && hit.clicked() {
            picked = Some(d);
            *month = None;
        }
        let color = if d == anchor {
            WHITE
        } else if !active || d.month() != first.month() {
            Color32::from_gray(158)
        } else if d == today {
            PINE
        } else {
            INK
        };
        if d == anchor || (active && (hit.hovered() || hit.has_focus())) {
            ui.painter()
                .circle_filled(center, cell * 0.47, if d == anchor { PINE } else { WASH });
        }
        ui.painter().text(
            center,
            Align2::CENTER_CENTER,
            d.day(),
            FontId::proportional(13.),
            color,
        );
        if d == today && d != anchor {
            ui.painter()
                .circle_filled(center + vec2(0., 10.), 1.7, PINE);
        }
    }
    picked
}

fn calendar_names(page: &Page) -> BTreeMap<String, String> {
    let mut map = page.calendars.clone();
    for e in page
        .items
        .iter()
        .flat_map(|x| std::iter::once(x).chain(&x.invitations))
    {
        if let Some(endpoint) = &e.endpoint {
            map.entry(endpoint.clone())
                .or_insert_with(|| e.calendar.clone());
        }
        for child in &e.copies {
            map.entry(child.endpoint.clone())
                .or_insert_with(|| child.calendar.clone());
        }
    }
    map
}

fn ink(e: &Event, names: &BTreeMap<String, String>) -> (Color32, Color32) {
    if e.standalone_copy {
        return (Color32::from_rgb(238, 241, 244), MUTED);
    }
    palette(
        names
            .keys()
            .position(|s| Some(s) == e.endpoint.as_ref())
            .unwrap_or(0),
    )
}

fn select_calendar(ui: &mut Ui, filter: &mut Option<String>, names: &BTreeMap<String, String>) {
    let all = filter.is_none();
    if ui
        .add_sized(
            [ui.available_width(), 31.],
            Button::selectable(all, "All calendars"),
        )
        .clicked()
    {
        *filter = None;
    }
    for (i, (k, n)) in names.iter().enumerate() {
        let chosen = filter.as_ref() == Some(k);
        let (r, hit) = ui.allocate_exact_size(vec2(ui.available_width(), 31.), Sense::click());
        let headline = label(n);
        let ambiguous = names
            .values()
            .filter(|other| label(other) == headline)
            .nth(1)
            .is_some();
        hit.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, n));
        if chosen || hit.hovered() || hit.has_focus() {
            ui.painter().rect_filled(
                r,
                7.,
                if chosen {
                    palette(i).0
                } else {
                    Color32::from_rgb(232, 237, 240)
                },
            );
        }
        ui.painter()
            .circle_filled(r.left_center() + vec2(12., 0.), 4.5, palette(i).1);
        let mut job = egui::text::LayoutJob::simple_singleline(
            if ambiguous { n.clone() } else { headline },
            FontId::proportional(13.5),
            INK,
        );
        job.wrap.max_width = (r.width() - 30.).max(25.);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let name = ui.painter().layout_job(job);
        ui.painter()
            .galley(r.left_center() + vec2(24., -name.size().y / 2.), name, INK);
        if hit.clicked() {
            *filter = if chosen { None } else { Some(k.clone()) };
        }
        hit.on_hover_text(n);
    }
}

fn nav_btn(ui: &mut Ui, on: bool, s: &str) -> bool {
    ui.add(
        Button::new(
            RichText::new(s)
                .size(13.)
                .family(view::semibold())
                .color(if on { PINE } else { MUTED }),
        )
        .fill(if on { WHITE } else { Color32::TRANSPARENT })
        .stroke(if on {
            Stroke::new(1_f32, EDGE)
        } else {
            Stroke::NONE
        })
        .min_size(vec2(44., 27.)),
    )
    .clicked()
}
fn title_row(
    ui: &mut Ui,
    entry: &Span<'_>,
    axis: Axis,
    chosen: bool,
    now: bool,
    next: bool,
    names: &BTreeMap<String, String>,
) -> egui::Response {
    let e = entry.event;
    let (bg, fg) = ink(e, names);
    let width = ui.available_width();
    let gutter = if width < 340. { 70. } else { 86. };
    let bottom = if e.all_day { 50. } else { 68. };
    let (r, hit) = ui.allocate_exact_size(vec2(width, bottom), Sense::click());
    let p = ui.painter_at(r);
    let start = if e.all_day {
        "All day".into()
    } else {
        axis.at(entry.start).format("%-I:%M %p").to_string()
    };
    p.text(
        r.min + vec2(0., 15.),
        Align2::LEFT_CENTER,
        &start,
        FontId::proportional(13.),
        if chosen { PINE } else { INK },
    );
    if !e.all_day {
        p.text(
            r.min + vec2(0., 37.),
            Align2::LEFT_CENTER,
            duration(entry.end - entry.start),
            FontId::proportional(12.),
            MUTED,
        );
    }
    let body = Rect::from_min_max(r.min + vec2(gutter, 0.), r.max - vec2(1., 1.));
    p.rect_filled(
        body,
        9.,
        if chosen || hit.hovered() || hit.has_focus() {
            bg
        } else {
            PAPER
        },
    );
    if chosen {
        p.rect_stroke(
            body,
            9.,
            Stroke::new(1.25_f32, fg),
            egui::StrokeKind::Inside,
        );
    }
    p.rect_filled(
        Rect::from_min_max(body.min + vec2(7., 9.), body.left_bottom() + vec2(10., -9.)),
        2.,
        fg,
    );
    let origin = body.min + vec2(21., if e.all_day { 16. } else { 21. });
    let state = if now {
        "NOW"
    } else if next {
        "NEXT"
    } else if e.response.as_deref() == Some("declined") {
        "DECLINED"
    } else if needs_review(&e.review) {
        "REVIEW"
    } else {
        ""
    };
    let badge = if state.is_empty() {
        0.
    } else {
        state.len() as f32 * 7. + 22.
    };
    if !state.is_empty() {
        p.text(
            pos2(body.right() - 12., origin.y),
            Align2::RIGHT_CENTER,
            state,
            FontId::proportional(11.),
            fg,
        );
    }
    let room = (body.right() - origin.x - badge - 10.).max(40.);
    let galley = p.layout(
        e.title.clone(),
        FontId::new(15.5, view::semibold()),
        INK,
        room,
    );
    let clip = Rect::from_min_size(origin - vec2(0., 10.), vec2(room, 20.));
    let title = if galley.rows.len() > 1 {
        let mut job = egui::text::LayoutJob::simple_singleline(
            e.title.replace('\n', " "),
            FontId::new(15.5, view::semibold()),
            INK,
        );
        job.wrap.max_width = room;
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        p.layout_job(job)
    } else {
        galley
    };
    p.with_clip_rect(clip.intersect(ui.clip_rect())).galley(
        origin - vec2(0., title.size().y / 2.),
        title,
        INK,
    );
    let mut metadata = label(&e.calendar);
    if let Some(location) = e
        .location
        .as_ref()
        .filter(|s| !s.is_empty() && !s.starts_with("http"))
    {
        metadata.push_str("   ·   ");
        metadata.push_str(location);
    } else if e.video.is_some() {
        metadata.push_str("   ·   Video call");
    }
    if e.standalone_copy {
        metadata.push_str("   ·   Availability");
    } else if !e.copies.is_empty() {
        metadata.push_str(&format!("   ·   {} linked", e.copies.len()));
    }
    if e.response.as_deref() == Some("needsAction") {
        metadata.push_str("   ·   Reply needed");
    }
    p.with_clip_rect(body.shrink2(vec2(12., 0.)).intersect(ui.clip_rect()))
        .text(
            origin + vec2(0., if e.all_day { 19. } else { 24. }),
            Align2::LEFT_CENTER,
            metadata,
            FontId::proportional(12.5),
            fg,
        );
    hit.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            true,
            format!("{start} {} {}", e.title, e.calendar),
        )
    });
    hit.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(format!(
            "{}\n{}\n{}",
            e.title,
            when(e, axis.start.timezone()),
            e.calendar
        ))
}

fn person(ui: &mut Ui, g: &Guest, i: usize) {
    let initials = if g.name.contains('@') {
        g.name.chars().take(1).collect::<String>()
    } else {
        g.name
            .split_whitespace()
            .filter_map(|s| s.chars().next())
            .take(2)
            .collect()
    };
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(31., 33.), Sense::hover());
        let (bg, fg) = palette((i + 2) % 6);
        ui.painter().circle_filled(r.center(), 15., bg);
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            initials.to_uppercase(),
            FontId::proportional(12.),
            fg,
        );
        let (state, fc, bc) = status(&g.response);
        let mut roles = vec![];
        if g.organizer {
            roles.push("Organizer");
        }
        if g.owner {
            roles.push("You");
        }
        if g.optional {
            roles.push("Optional");
        }
        if g.room {
            roles.push("Room");
        }
        let role = roles.join(" · ");
        let title = if g.additional > 0 {
            format!("{} +{}", g.name, g.additional)
        } else {
            g.name.clone()
        };
        ui.allocate_ui_with_layout(
            vec2(
                (ui.available_width() - if state == "Awaiting reply" { 114. } else { 86. })
                    .max(76.),
                32.,
            ),
            Layout::top_down(Align::Min),
            |ui| {
                ui.spacing_mut().item_spacing.y = 2.;
                ui.add(
                    egui::Label::new(RichText::new(title).size(14.).family(view::semibold()))
                        .truncate(),
                )
                .on_hover_text(&g.email);
                let line = if role.is_empty() {
                    g.email.clone()
                } else if g.email.is_empty() || g.email == g.name {
                    role
                } else {
                    format!("{} · {}", role, g.email)
                };
                if !line.is_empty() && line != g.name {
                    ui.add(
                        egui::Label::new(RichText::new(&line).size(12.).color(MUTED)).truncate(),
                    )
                    .on_hover_text(line);
                }
            },
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            chip(ui, state, fc, bc)
        });
    });
    if !g.comment.is_empty() {
        small(ui, &g.comment);
    }
}
pub(super) fn open(ui: &mut Ui, text: &str, url: &str, emphasis: bool) {
    open_named(ui, text, url, emphasis, text);
}
pub(super) fn open_named(ui: &mut Ui, text: &str, url: &str, emphasis: bool, label: &str) {
    if !url.starts_with("https://") {
        return;
    }
    let button = Button::new(
        RichText::new(text)
            .size(13.5)
            .family(view::semibold())
            .color(if emphasis { WHITE } else { PINE }),
    )
    .fill(if emphasis { PINE } else { WASH })
    .min_size(vec2(66., 32.));
    let button = ui.add(button).on_hover_text(url);
    ui.ctx()
        .accesskit_node_builder(button.id, |node| node.set_label(label));
    if button.clicked() {
        ui.ctx().open_url(egui::OpenUrl::new_tab(url));
    }
}
fn details_panel(ui: &mut Ui, e: &Event, sample: bool, tz: Tz) {
    let d = e.details.as_ref().filter(|_| !e.standalone_copy);
    let response = e.response.as_deref().map(status);
    if let Some((r, fg, bg)) = response {
        ui.horizontal(|ui| {
            small(ui, "Your response");
            chip(ui, r, fg, bg);
        });
    }
    if !e.standalone_copy {
        let host = d
            .map(|m| m.organizer.as_str())
            .filter(|s| !s.is_empty())
            .or(e.organizer.as_deref());
        if let Some(org) = host {
            ui.horizontal(|ui| {
                small(ui, "Organizer");
                ui.add(egui::Label::new(RichText::new(org).size(13.)).wrap());
            });
        }
        if let Some(s) = &e.location {
            if s.starts_with("https://") && !s.chars().any(char::is_whitespace) && !sample {
                open(ui, "Open meeting link ↗", s, true);
            } else {
                ui.label(s);
            }
        }
        if e.video.is_some() || e.open_url.is_some() {
            ui.horizontal_wrapped(|ui| {
                if let Some(url) = e.video.as_deref() {
                    open(ui, "Join call ↗", url, true);
                    if ui
                        .button("Copy link")
                        .on_hover_text("Copy meeting link")
                        .clicked()
                    {
                        ui.ctx().copy_text(url.to_owned());
                    }
                }
                if let Some(url) = &e.open_url {
                    open(
                        ui,
                        if e.response.as_deref() == Some("needsAction")
                            && d.is_none_or(|d| d.control.is_none())
                        {
                            "Respond ↗"
                        } else {
                            "Open original ↗"
                        },
                        url,
                        e.video.is_none(),
                    );
                }
            });
        }
    }
    if let Some(d) = d {
        if d.repeating || !d.conference.is_empty() || !d.zone.is_empty() {
            ui.horizontal_wrapped(|ui| {
                if d.repeating {
                    small(ui, "Recurring event");
                }
                if !d.conference.is_empty() {
                    small(ui, &d.conference);
                }
                if !d.zone.is_empty() {
                    small(ui, format!("Event time zone  ·  {}", d.zone));
                }
            });
        }
        if !d.guests.is_empty() {
            divider(ui);
            section(ui, format!("Guests   {}", d.guests.len()));
            let mut counts = [0; 4];
            for guest in &d.guests {
                counts[match guest.response.as_str() {
                    "accepted" => 0,
                    "tentative" => 1,
                    "declined" => 2,
                    _ => 3,
                }] += 1;
            }
            let summary = counts
                .iter()
                .zip(["going", "maybe", "declined", "awaiting reply"])
                .filter(|(n, _)| **n > 0)
                .map(|(n, k)| format!("{n} {k}"))
                .collect::<Vec<_>>()
                .join("   ·   ");
            small(ui, summary);
            if d.guests.len() > 6 {
                ScrollArea::vertical()
                    .id_salt(("guest-list", &e.id))
                    .max_height(245.)
                    .show(ui, |ui| {
                        for (i, g) in d.guests.iter().enumerate() {
                            person(ui, g, i);
                        }
                    });
            } else {
                for (i, g) in d.guests.iter().enumerate() {
                    person(ui, g, i);
                }
            }
        }
        if !d.notes.is_empty() || !d.links.is_empty() {
            divider(ui);
            section(ui, "Notes");
            if !d.notes.is_empty() {
                ui.add(
                    egui::Label::new(RichText::new(&d.notes).size(14.))
                        .wrap()
                        .selectable(true),
                );
            }
            for url in &d.links {
                if Some(url) != e.video.as_ref() {
                    ui.add(egui::Hyperlink::from_label_and_url(url, url).open_in_new_tab(true));
                }
            }
        }
        if !d.files.is_empty() {
            divider(ui);
            section(ui, format!("Attachments   {}", d.files.len()));
            for file in &d.files {
                ui.horizontal_wrapped(|ui| {
                    let ext = if file.kind == "application/pdf" {
                        "PDF"
                    } else {
                        "File"
                    };
                    chip(ui, ext, MUTED, PAPER);
                    if let Some(url) = file.url.as_deref().filter(|s| s.starts_with("https://")) {
                        ui.hyperlink_to(format!("{} ↗", file.name), url)
                            .on_hover_text(url);
                    } else {
                        ui.label(format!("{} · Open in original", file.name));
                    }
                });
            }
        }
    }
    if !e.copies.is_empty() {
        divider(ui);
        let calendars = e
            .copies
            .iter()
            .map(|c| &c.endpoint)
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        section(
            ui,
            format!(
                "Reserved on {} other calendar{}",
                calendars,
                if calendars == 1 { "" } else { "s" }
            ),
        );
        for c in &e.copies {
            Frame::new()
                .fill(PAPER)
                .corner_radius(8)
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(
                        RichText::new(format!("{}   ·   {}", label(&c.calendar), c.title))
                            .family(view::semibold())
                            .size(14.),
                    );
                    small(ui, interval_in(&c.start, &c.end, c.all_day, tz));
                    let audience = if sample {
                        "Example"
                    } else if c.verified {
                        "Verified"
                    } else if c.evidence.as_deref() == Some("covered_local_hold") {
                        "Kept only here"
                    } else if matches!(
                        c.evidence.as_deref(),
                        Some("historical_block_same_time" | "covered_historical_block")
                    ) {
                        "Notion Calendar"
                    } else {
                        "Unverified"
                    };
                    let state = match c.busy {
                        Some(true) => "Busy",
                        Some(false) => "Free",
                        None => "Availability unknown",
                    };
                    small(
                        ui,
                        format!(
                            "{audience}   ·   {state}   ·   {}",
                            view::human(c.privacy.as_deref().unwrap_or("unknown"))
                        ),
                    );
                    let creator = match c.creator.as_deref() {
                        Some("destination") => &c.calendar,
                        Some(s) => s,
                        None => "Unknown",
                    };
                    small(ui, format!("Creator   {creator}"));
                    if let Some(s) = c.organizer.as_deref() {
                        small(ui, format!("Organizer   {s}"));
                    }
                    if let Some(s) = &c.coverage {
                        small(ui, s);
                    }
                    if let Some(s) = &c.evidence {
                        small(ui, view::human(s));
                    }
                    if !sample && let Some(t) = &c.checked_at {
                        small(ui, format!("Checked {}", view::local_stamp(t)));
                    }
                });
        }
        small(
            ui,
            "People with free/busy access see only Busy. Titles depend on the destination’s permissions.",
        );
    }
}

impl Agenda {
    fn zones_ui(&mut self, ui: &mut Ui) {
        let before = self.zones;
        let display = self.display_zone();
        let compare = self.zones.comparison.filter(|&tz| tz != display);
        let now = Utc::now();
        let label = if let Some(z) = compare {
            format!("{}  /  {}", zones::title(display), zones::title(z))
        } else {
            format!(
                "{}   {}",
                zones::title(display),
                Axis::new(self.anchor, display).at(720).format("%Z")
            )
        };
        ui.menu_button(label, |ui| {
            ui.set_min_width(238.);
            section(ui, "Time zones");
            for n in 0..2 {
                let (name, selected, reset) = if n == 0 {
                    ("Display", self.zones.primary, "Follow computer")
                } else {
                    ("Compare", self.zones.comparison, "Off")
                };
                let caption = selected.map(zones::title).unwrap_or_else(|| reset.into());
                ui.menu_button(format!("{name}   ·   {caption}"), |ui| {
                    if let Some(choice) =
                        zones::picker(ui, &mut self.nav.zone_query[n], selected, reset, now)
                    {
                        if n == 0 {
                            self.zones.primary = choice;
                        } else {
                            self.zones.comparison = choice;
                        }
                    }
                });
            }
            if let Some(z) = compare
                && ui.button("Swap time zones").clicked()
            {
                self.zones.primary = Some(z);
                self.zones.comparison = Some(display);
                ui.close();
            }
            ui.separator();
            for z in [Some(display), compare].into_iter().flatten() {
                small(
                    ui,
                    format!(
                        "{}    {}",
                        zones::title(z),
                        now.with_timezone(&z).format("%a %-I:%M %p  %Z")
                    ),
                );
            }
        })
        .response
        .on_hover_text("Time zones  ·  Follow this computer or compare two cities");
        if before != self.zones {
            self.nav.zone_save_error = !self.sample && self.zones.save().is_err();
            self.zone_changed();
        }
        if self.nav.zone_save_error {
            small(ui, "Couldn’t save the time zone on this device.");
        }
    }

    fn zone_changed(&mut self) {
        let today = self.today();
        if !self.sample && self.anchor == self.last_today {
            self.anchor = today;
        }
        self.last_today = today;
        self.nav.month = None;
        self.nav.jump = true;
        self.selection = None;
    }

    pub fn show_event(&mut self, id: &str) -> bool {
        let Some(parent) = self
            .page
            .items
            .iter()
            .find(|e| e.id == id || e.invitations.iter().any(|i| i.id == id))
        else {
            return false;
        };
        // Direct a reply to the selected account even when the original and
        // a second invitation are grouped on the calendar.
        let child = parent
            .invitations
            .iter()
            .find(|i| i.id == id && i.endpoint.is_some());
        let event = child.unwrap_or(parent);
        self.nav.query.clear();
        self.nav.jump = true;
        self.nav.compact_open = true;
        self.filter = child.and_then(|i| i.endpoint.clone());
        self.show_all = !self.review.visible(&event.id);
        self.selection = Some(key(event));
        true
    }
    fn navigate(&mut self, day: NaiveDate) {
        if !(1901..=9998).contains(&day.year()) {
            return;
        }
        self.anchor = day;
        self.nav.month = None;
        self.nav.jump = true;
        self.nav.compact_open = false;
        self.selection = None;
        self.new_title = None;
    }
    fn step(&mut self, direction: i64) {
        if self.mode == Mode::Month {
            let month = chrono::Months::new(1);
            let next = if direction > 0 {
                self.anchor + month
            } else {
                self.anchor - month
            };
            self.navigate(next);
            return;
        }
        let days = if self.mode == Mode::Day { 1 } else { 7 };
        if let Some(date) = self
            .anchor
            .checked_add_signed(chrono::TimeDelta::days(direction * days))
        {
            self.navigate(date);
        }
    }

    fn tools(
        &mut self,
        ui: &mut Ui,
        worker: &mut Worker,
        connected: bool,
        paired: bool,
        names: &BTreeMap<String, String>,
    ) {
        if !self.nav.tools {
            return;
        }
        let mut show = true;
        egui::Window::new("Calendar sources")
            .open(&mut show)
            .default_width(485.)
            .resizable(true)
            .vscroll(true)
            .show(ui.ctx(), |ui| {
                if paired && ui.button("Paired calendars").clicked() {
                    self.switch(false);
                    self.paired = true;
                }
                if connected && ui.button("Connected calendars").clicked() {
                    #[cfg(target_os = "macos")]
                    if !self.remember_device(&[]) {
                        return;
                    }
                    self.switch(false);
                }
                if self.sample && ui.button("Five commitments example").clicked() {
                    self.switch(true);
                    self.story = true;
                    self.mode = Mode::Day;
                }
                #[cfg(target_os = "macos")]
                self.picker(ui, worker);
                if !self.sample
                    && !self.daily.offline
                    && self.filter.is_none()
                    && self.device_keys.is_empty()
                {
                    self.projection.ui(
                        ui,
                        worker,
                        if self.paired { "paired" } else { "connected" },
                        names,
                    );
                }
            });
        self.nav.tools &= show;
    }

    fn sidebar(&mut self, ui: &mut Ui, names: &BTreeMap<String, String>) {
        let today = self.today();
        ScrollArea::vertical().id_salt("calendars").show(ui, |ui| {
            if let Some(day) = mini_month(ui, self.anchor, &mut self.nav.month, false, today) {
                self.navigate(day);
            }
            divider(ui);
            section(ui, "Calendars");
            select_calendar(ui, &mut self.filter, names);
            if self.filter.is_none() {
                ui.checkbox(&mut self.show_all, "Show copies");
            }
            divider(ui);
            if ui.button("Calendar sources").clicked() {
                self.nav.tools = true;
            }
            if self.paired {
                small(ui, "Paired calendars · edits within 30 days");
            }
            if self.sample {
                chip(ui, "Example calendar", PINE, WASH);
            }
        });
    }

    fn controls(&mut self, ui: &mut Ui, sidebar: bool, names: &BTreeMap<String, String>) {
        let today = self.today();
        let current = if self.sample { example_date() } else { today };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.;
            if ui
                .button(if self.sample { "Example day" } else { "Today" })
                .clicked()
            {
                self.navigate(current);
            }
            if ui
                .add_enabled(
                    self.anchor.year() > 1901 || self.anchor.month() > 1,
                    Button::new("‹").min_size(vec2(28., 28.)),
                )
                .on_hover_text("Previous  ·  Left arrow")
                .clicked()
            {
                self.step(-1);
            }
            if ui
                .add_enabled(
                    self.anchor.year() < 9998 || self.anchor.month() < 12,
                    Button::new("›").min_size(vec2(28., 28.)),
                )
                .on_hover_text("Next  ·  Right arrow")
                .clicked()
            {
                self.step(1);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                Frame::new()
                    .inner_margin(Margin::same(3))
                    .corner_radius(9)
                    .fill(PAPER)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.x = 1.;
                        for (mode, s) in [
                            (Mode::Agenda, "Agenda"),
                            (Mode::Month, "Month"),
                            (Mode::Week, "Week"),
                            (Mode::Day, "Day"),
                        ] {
                            if nav_btn(ui, self.mode == mode, s) {
                                self.mode = mode;
                                self.nav.jump = true;
                            }
                        }
                    });
            });
        });
        ui.add_space(3.);
        ui.horizontal_wrapped(|ui| {
            let title = self
                .anchor
                .format(if self.mode == Mode::Month {
                    "%B %Y"
                } else if ui.available_width() > 410. {
                    "%A, %B %-d"
                } else {
                    "%a, %b %-d"
                })
                .to_string();
            if sidebar {
                ui.label(RichText::new(title).size(25.).family(view::semibold()));
            } else {
                let date_menu = ui
                    .menu_button(
                        RichText::new(format!("{title}    "))
                            .size(21.)
                            .family(view::semibold()),
                        |ui| {
                            ui.set_width(208.);
                            if let Some(day) =
                                mini_month(ui, self.anchor, &mut self.nav.month, false, today)
                            {
                                self.navigate(day);
                                ui.close();
                            }
                        },
                    )
                    .response;
                let center = date_menu.rect.right_center() - vec2(14., 0.);
                ui.painter().add(egui::Shape::line(
                    vec![
                        center + vec2(-4., -2.),
                        center + vec2(0., 2.),
                        center + vec2(4., -2.),
                    ],
                    Stroke::new(1.6_f32, MUTED),
                ));
            }
            if self.anchor == today && !self.sample {
                chip(ui, "Today", PINE, WASH);
            }
            self.zones_ui(ui);
            ui.menu_button("Go to", |ui| {
                ui.label("Date  ·  YYYY-MM-DD");
                let field = ui.text_edit_singleline(&mut self.nav.date_query);
                let date = self
                    .nav
                    .date_query
                    .trim()
                    .parse::<NaiveDate>()
                    .ok()
                    .filter(|d| (1901..=9998).contains(&d.year()));
                if (ui
                    .add_enabled(date.is_some(), Button::new("Show date"))
                    .clicked()
                    || (field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))))
                    && let Some(date) = date
                {
                    self.navigate(date);
                    ui.close();
                }
                small(ui, "D Day · W Week · M Month · A Agenda · T Today");
                small(ui, "← → Dates · ↑ ↓ Events · R Review · I Invitations");
            });
            if self.can_create()
                && self.editable_date()
                && ui
                    .add(
                        Button::new(
                            RichText::new("+ New event")
                                .family(view::semibold())
                                .color(WHITE),
                        )
                        .fill(PINE)
                        .min_size(vec2(102., 30.)),
                    )
                    .on_hover_text("Create an event  ·  ⌘N")
                    .clicked()
            {
                self.begin_event();
            }
            if !sidebar {
                ui.menu_button("Calendars", |ui| {
                    ui.set_width(230.);
                    select_calendar(ui, &mut self.filter, names);
                    if self.filter.is_none() {
                        ui.checkbox(&mut self.show_all, "Show copies");
                    }
                    if ui.button("Calendar sources").clicked() {
                        self.nav.tools = true;
                        ui.close();
                    }
                });
            }
        });
        ui.horizontal(|ui| {
            let hide_query = self.nav.query.is_empty();
            let reserve = if hide_query { 88. } else { 126. };
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.nav.query)
                    .desired_width((ui.available_width() - reserve).max(95.))
                    .margin(Margin::symmetric(9, 7))
                    .hint_text(if ui.available_width() > 445. {
                        "Search events, guests and notes"
                    } else {
                        "Search this view"
                    }),
            );
            if self.nav.search_focus {
                edit.request_focus();
                self.nav.search_focus = false;
            }
            if !hide_query && ui.button("×").on_hover_text("Clear search").clicked() {
                self.nav.query.clear();
            }
            if ui
                .button("Refresh")
                .on_hover_text("Refresh calendar")
                .clicked()
            {
                self.refresh();
            }
        });
        ui.add_space(2.);
    }
    fn editor(&mut self, ui: &mut Ui, worker: &mut Worker, e: &Event) {
        if !self.sample
            && self.error.is_none()
            && self.page.errors.is_empty()
            && self
                .last_read
                .is_some_and(|t| t.elapsed() < Duration::from_secs(300))
            && !e.standalone_copy
            && e.editable
            && let (Some(endpoint), Some(remote_id), Some(revision)) = (
                e.endpoint.as_deref(),
                e.remote_id.as_deref(),
                e.revision.as_deref(),
            )
            && !endpoint.is_empty()
            && !remote_id.is_empty()
            && !revision.is_empty()
        {
            if let Some(value) = &mut self.new_title {
                let id = ui.label("Title on original calendar").id;
                ui.text_edit_singleline(value).labelled_by(id);
                if let Some(error) = &self.rename_error {
                    ui.colored_label(Color32::DARK_RED, error);
                }
                let ready = !value.trim().is_empty()
                    && value.trim() != e.title
                    && !worker.pending.contains_key(&Job::Rename);
                if view::primary(ui, "Save on original", ready) {
                    let args = words(&[
                        "edit-title",
                        "--calendar",
                        endpoint,
                        "--event",
                        remote_id,
                        "--revision",
                        revision,
                        "--confirm",
                    ]);
                    worker.start(
                        ui.ctx(),
                        Job::Rename,
                        "Updating original event",
                        args,
                        Some(Zeroizing::new(value.trim().to_string())),
                    );
                }
                if ui.button("Cancel edit").clicked() {
                    self.new_title = None;
                    self.rename_error = None;
                }
            } else if ui.button("Rename original event").clicked() {
                self.new_title = Some(e.title.clone());
            }
        }
    }

    fn choose(&mut self, k: Key, open: bool) {
        if self.selection.as_ref() != Some(&k) {
            self.selection = Some(k);
            self.new_title = None;
            self.rename_error = None;
        }
        if open {
            self.nav.compact_open = true;
        }
    }

    fn keys(&mut self, ui: &Ui) {
        if self.actions.active() || self.review.is_open() || ui.ctx().is_popup_open() {
            return;
        }
        if self.can_create()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::N))
        {
            self.begin_event();
            return;
        }
        if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)) {
            self.nav.search_focus = true;
        }
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.nav.query.clear();
            self.nav.compact_open = false;
            self.nav.tools = false;
        }
        if ui.ctx().wants_keyboard_input() || self.nav.tools || self.new_title.is_some() {
            return;
        }
        let pressed = |k| ui.input(|i| i.modifiers.is_none() && i.key_pressed(k));
        use egui::Key::*;
        if pressed(ArrowLeft) {
            self.step(-1);
        }
        if pressed(ArrowRight) {
            self.step(1);
        }
        if pressed(T) {
            self.navigate(if self.sample {
                example_date()
            } else {
                self.today()
            });
        }
        if pressed(D) {
            self.mode = Mode::Day;
        }
        if pressed(W) {
            self.mode = Mode::Week;
        }
        if pressed(M) {
            self.mode = Mode::Month;
        }
        if !self.sample && pressed(I) {
            self.review.open_invitations();
        } else if !self.sample && ui.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, R)) {
            self.open_review();
        } else if !self.sample && pressed(R) {
            let id = self
                .selection
                .as_ref()
                .map(|(_, id)| id.as_str())
                .unwrap_or("");
            self.review.open(id);
        }
        if pressed(A) {
            self.mode = Mode::Agenda;
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, worker: &mut Worker, connected: bool, paired: bool) {
        if self.zone_check.elapsed() >= Duration::from_secs(60) {
            self.zone_check = Instant::now();
            let prior = self.display_zone();
            self.system = Zones::system();
            if self.display_zone() != prior {
                self.zone_changed();
            }
        }
        if self.last_today != self.today() && !self.actions.active() {
            self.zone_changed();
        }
        let prior_display = self.daily.preferences(self.mode);
        self.keys(ui);
        let bounds = ui.available_rect_before_wrap();
        let wide = bounds.width()
            >= if matches!(self.mode, Mode::Week | Mode::Month) {
                1520.
            } else {
                1080.
            };
        let split = bounds.width()
            >= if matches!(self.mode, Mode::Week | Mode::Month) {
                1180.
            } else {
                775.
            };
        let rail = if wide { 235. } else { 0. };
        let info = if split {
            (bounds.width() * 0.322).clamp(325., 440.)
        } else {
            0.
        };
        let central = Rect::from_min_max(bounds.min + vec2(rail, 0.), bounds.max - vec2(info, 0.));
        if split {
            self.nav.compact_open = false;
        }
        let mut main = sub(
            ui,
            central,
            "day",
            WHITE,
            vec2(if wide { 24. } else { 16. }, 18.),
        );
        let names = calendar_names(&self.page);
        let previous = (self.filter.clone(), self.show_all);
        if wide {
            let mut side = sub(
                ui,
                Rect::from_min_size(bounds.min, vec2(rail, bounds.height())),
                "sidebar",
                PAPER,
                vec2(16., 15.),
            );
            self.sidebar(&mut side, &names);
        }
        self.controls(&mut main, wide, &names);
        self.owner_sheet(ui.ctx(), worker);
        self.action_notice(&mut main);
        self.tools(ui, worker, connected, paired, &names);
        if previous != (self.filter.clone(), self.show_all) {
            self.selection = None;
            self.nav.jump = true;
            self.nav.compact_open = false;
            self.new_title = None;
            self.projection = Default::default();
        }
        let zone = self.display_zone();
        let now = Utc::now().with_timezone(&zone);
        let today = now.date_naive();
        if !self.sample {
            ui.ctx().request_repaint_after(Duration::from_secs(15));
        }
        if !self.sample {
            self.daily_controls(&mut main);
            if !self.daily.offline {
                self.daily
                    .update_preferences(ui.ctx(), prior_display, self.mode);
            }
        }
        if !self.sample
            && !self.paired
            && !connected
            && self.device_keys.is_empty()
            && !self.daily.offline
        {
            main.add_space(30.);
            main.heading("Your day starts here");
            main.label("Add a calendar in Accounts or select calendars from this computer.");
            if paired && main.button("Open paired calendars").clicked() {
                self.switch(false);
                self.paired = true;
            }
            if main.button("Calendar sources").clicked() {
                self.nav.tools = true;
            }
            if main.button("Explore an example").clicked() {
                self.switch(true);
            }
            return;
        }
        if !self.daily.offline {
            self.load(main.ctx(), worker);
        }
        if !self
            .daily
            .covers(self.anchor, self.mode, self.display_zone())
        {
            main.label("These dates or this view were not saved. Reopen the last saved view or reconnect to read them.");
            return;
        }
        if !self.loaded {
            main.horizontal(|ui| {
                ui.spinner();
                small(ui, "Loading your calendar…");
            });
            return;
        }

        if let Some(error) = &self.error {
            main.colored_label(Color32::DARK_RED, error);
            if main.button("Retry calendar").clicked() {
                self.refresh();
                return;
            }
            if self.page.items.is_empty() {
                return;
            }
            small(
                &mut main,
                "Showing the last successful read. Refresh when the connection is available.",
            );
        }
        for error in &self.page.errors {
            let message = error
                .as_str()
                .or_else(|| error["error"].as_str())
                .or_else(|| error["message"].as_str())
                .unwrap_or("A calendar could not be read.");
            let source = error["calendar"].as_str().unwrap_or_default();
            main.colored_label(Color32::DARK_RED, format!("{source} {message}").trim());
        }
        #[cfg(target_os = "macos")]
        if !self.device_keys.is_empty() {
            self.coverage(&mut main);
        }
        if self.story && self.filter.is_none() {
            main.collapsing("My Agenda example", |ui| {
                crate::projection::show_result(ui, &self.page.projection)
            });
        }
        let rows: Vec<_> = if self.show_all && self.filter.is_none() {
            names
                .keys()
                .flat_map(|k| calendar_view(&self.page.items, Some(k)))
                .collect()
        } else {
            calendar_view(&self.page.items, self.filter.as_deref())
        };
        let (first, count) = self.range();
        let dates: Vec<_> = (0..count)
            .map(|n| Axis::new(first + Days::new(n), zone))
            .collect();
        let visible: Vec<_> = rows
            .iter()
            .map(Cow::as_ref)
            .filter(|e| {
                (self.show_all || self.review.visible(&e.id))
                    && matches_query(e, &self.nav.query)
                    && dates.iter().any(|d| d.bounds(e).is_some())
            })
            .collect();
        let current_day = !self.sample && dates.iter().any(|d| d.date == today);
        let (active, next) = if current_day {
            agenda_highlights(&visible, now.timestamp())
        } else {
            (vec![], vec![])
        };
        let chronological: Vec<_> = dates
            .iter()
            .flat_map(|day| on_date(*day, &visible))
            .map(|x| x.event)
            .collect();
        let initial = active
            .first()
            .or(next.first())
            .or_else(|| {
                let day = dates.iter().find(|day| day.date == self.anchor)?;
                chronological
                    .iter()
                    .find(|e| !e.standalone_copy && day.bounds(e).is_some())
            })
            .or_else(|| chronological.iter().find(|e| !e.standalone_copy))
            .or(chronological.first())
            .map(|e| key(e));
        let mut selected = self
            .selection
            .clone()
            .filter(|s| visible.iter().any(|e| key(e) == *s))
            .or_else(|| initial.clone());
        let mut jump = self.nav.jump || (self.selection.is_none() && selected.is_some());
        let mut find_event = !self.nav.query.is_empty();
        self.nav.jump = false;
        let keyboard = !self.actions.active()
            && !self.review.is_open()
            && !self.nav.tools
            && self.new_title.is_none()
            && !ui.ctx().wants_keyboard_input()
            && !ui.ctx().is_popup_open();
        let mut open_sheet = keyboard && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if keyboard && !chronological.is_empty() {
            let step = main.input(|i| {
                i32::from(i.key_pressed(egui::Key::ArrowDown))
                    - i32::from(i.key_pressed(egui::Key::ArrowUp))
            });
            if step != 0 {
                let pos = chronological
                    .iter()
                    .position(|e| Some(key(e)) == selected)
                    .unwrap_or(0);
                let n = (pos as i32 + step).clamp(0, chronological.len() as i32 - 1) as usize;
                selected = Some(key(chronological[n]));
                find_event = true;
                jump = true;
            }
        }
        if current_day && let Some(e) = active.first().or(next.first()) {
            let (bg, fg) = ink(e, &names);
            Frame::new()
                .fill(bg)
                .inner_margin(Margin::symmetric(12, 9))
                .corner_radius(10)
                .show(&mut main, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let t = if active.is_empty() { "Up next" } else { "Now" };
                        ui.label(
                            RichText::new(t)
                                .color(fg)
                                .family(view::semibold())
                                .size(13.),
                        );
                        let at = zones::instant(&e.start, zone)
                            .map(|t| t.format("%-I:%M %p").to_string())
                            .unwrap_or_default();
                        let size = (ui.available_width()
                            - if e.video.is_some() { 93. } else { 0. })
                        .max(85.);
                        if ui
                            .add_sized(
                                [size, 27.],
                                Button::new(
                                    RichText::new(format!("{at}   {}", e.title))
                                        .family(view::semibold())
                                        .color(INK),
                                )
                                .frame(false)
                                .truncate(),
                            )
                            .clicked()
                        {
                            selected = Some(key(e));
                            find_event = true;
                            jump = true;
                            open_sheet = true;
                        }
                        if let Some(url) = &e.video {
                            open(ui, "Join ↗", url, true);
                        }
                    });
                });
        }
        let empty = visible.is_empty();
        if empty
            && self.page.errors.is_empty()
            && (self.mode == Mode::Agenda || !self.nav.query.is_empty())
        {
            main.add_space(30.);
            main.heading(if self.nav.query.is_empty() {
                "No events in this view"
            } else {
                "No matching events"
            });
        }
        let mut action = None;
        let comparison = self.zones.comparison.filter(|&z| z != zone);
        let window = if self.paired {
            self.source_zone.map(|tz| {
                let start = self.source_today();
                (
                    zones::boundary(start, tz),
                    zones::boundary(start + Days::new(30), tz),
                )
            })
        } else {
            None
        };
        if window.is_some_and(|(start, end)| {
            dates.first().unwrap().start < start || dates.last().unwrap().end > end
        }) {
            small(
                &mut main,
                "Outside the next 30 days you can browse. Editing remains limited to the next 30 days.",
            );
        }
        if self.mode == Mode::Month {
            action = time_grid::month(
                &mut main,
                &dates,
                &visible,
                &names,
                self.anchor,
                selected.as_ref(),
                (!self.sample).then_some(today),
            );
            if let Some(time_grid::Action::Select(k)) = &action {
                selected = Some(k.clone());
                open_sheet = true;
            }
        } else if self.mode != Mode::Agenda {
            let marker = (first, self.mode as u8, zone);
            let grid = time_grid::Grid {
                dates: &dates,
                events: &visible,
                names: &names,
                selected: selected.as_ref(),
                now: (!self.sample).then_some(now),
                comparison,
                window,
                create: self.can_create()
                    && self.nav.query.is_empty()
                    && self.page.errors.is_empty(),
                work: self.daily.work,
                jump: self.nav.grid_shown != Some(marker) || jump,
                find_event,
            };
            action = grid.show(&mut main);
            self.nav.grid_shown = Some(marker);
            if let Some(time_grid::Action::Select(k)) = &action {
                selected = Some(k.clone());
                open_sheet = true;
            }
        } else {
            self.nav.grid_shown = None;
            ScrollArea::vertical()
                .id_salt(("schedule", self.mode as u8, first))
                .auto_shrink([false, false])
                .show(&mut main, |ui| {
                    let mut scrolled = false;
                    for day in &dates {
                        let entries = on_date(*day, &visible);
                        if entries.is_empty() {
                            continue;
                        }
                        if count > 1 {
                            section(ui, day.date.format("%A, %B %-d").to_string());
                        }
                        for entry in &entries {
                            let e = entry.event;
                            let chosen = Some(key(e)) == selected;
                            let is_now = active.iter().any(|x| key(x) == key(e));
                            let up = next.iter().any(|x| key(x) == key(e));
                            let hit = title_row(ui, entry, *day, chosen, is_now, up, &names);
                            if chosen && jump && !scrolled {
                                hit.scroll_to_me(Some(Align::Center));
                                scrolled = true;
                            }
                            if hit.clicked() {
                                selected = Some(key(e));
                                open_sheet = true;
                            }
                        }
                    }
                });
        }
        let selected_event = selected
            .as_ref()
            .and_then(|k| visible.iter().find(|e| key(e) == *k))
            .map(|e| (*e).clone());
        match action {
            Some(time_grid::Action::Day(date)) => {
                self.mode = Mode::Day;
                self.navigate(date);
                return;
            }
            Some(time_grid::Action::Create(at, end)) => self.begin_span(at, end),
            _ => (),
        }
        if let Some(k) = selected {
            self.choose(k, open_sheet);
        }
        if split || self.nav.compact_open {
            let pane = if split {
                Rect::from_min_max(pos2(central.right(), bounds.top()), bounds.max)
            } else {
                bounds
            };
            let mut detail = sub(
                ui,
                pane,
                "detail",
                PAPER,
                vec2(if wide { 22. } else { 16. }, 20.),
            );
            ui.painter().vline(
                pane.left(),
                pane.top()..=pane.bottom(),
                Stroke::new(1_f32, EDGE),
            );
            if !split && detail.button("‹  Schedule").clicked() {
                self.nav.compact_open = false;
            }
            if let Some(e) = selected_event {
                let (bg, fg) = ink(&e, &names);
                ScrollArea::vertical().id_salt(("info",key(&e))).auto_shrink([false,false]).show(&mut detail,|ui|{
                    ui.spacing_mut().item_spacing.y=10.;
                    ui.horizontal(|ui|{dot(ui,fg);clipped(ui,RichText::new(label(&e.calendar)).color(MUTED).size(13.));});
                    ui.add(egui::Label::new(RichText::new(&e.title).size(24.).family(view::semibold())).wrap());
                    ui.label(RichText::new(when(&e,zone)).size(14.).family(view::semibold()).color(fg));
                    if let Some(z)=comparison && !e.all_day {small(ui,format!("{}   ·   {}",zones::title(z),when(&e,z)));}
                    if e.standalone_copy {chip(ui,"Availability block",fg,bg);}
                    let linked=self.review.linked_count(&e);
                    if linked>0 {muted(ui,format!("{linked} related entries grouped for display only. Show copies to inspect every entry."));}
                    if needs_review(&e.review){muted(ui,"Unverified reservation. Open Review to inspect the evidence before making changes.");}
                    if !self.daily.offline && ui.button(if needs_review(&e.review){"Review this time"}else{"Why is this time busy?"}).on_hover_text("Review this entry  ·  R").clicked(){self.review.open(&e.id);}
                    if !self.daily.offline { self.editor(ui,worker,&e); }
                    self.owner_buttons(ui, &e);
                    details_panel(ui,&e,self.sample,zone);
                    for invite in &e.invitations {
                        divider(ui);section(ui,format!("Also invited · {}",invite.calendar));
                        self.owner_buttons(ui, invite);
                        details_panel(ui,invite,self.sample,zone);
                    }
                    divider(ui);
                    ui.horizontal_wrapped(|ui|{
                        if let Some(busy)=e.busy {small(ui,if busy{"Busy"}else{"Free"});}
                        if let Some(reason) = &e.evidence { small(ui,view::human(reason)); }
                        if let Some(p)=&e.privacy{small(ui,view::human(p));}
                    });
                });
            } else {
                small(&mut detail, "Select an event to see its details.");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_ui::Screen;
    fn draw_keys(agenda: &mut Agenda, ctx: &egui::Context, w: &mut Worker) {
        agenda.review_panel(ctx, w, &json!({}));
        egui::CentralPanel::default().show(ctx, |ui| agenda.keys(ui));
    }
    #[test]
    fn review_keys_search_back_and_draft_boundaries() {
        use egui::{Key, Modifiers};
        let mut app = Agenda {
            loaded: true,
            ..Default::default()
        };
        let mut screen = Screen::new();
        screen.key(Key::R, Modifiers::NONE, |c, w| draw_keys(&mut app, c, w));
        screen.events(vec![], |c, w| draw_keys(&mut app, c, w));
        assert!(screen.has("Search review") && screen.has("Close review"));
        screen.key(Key::F, Modifiers::COMMAND, |c, w| draw_keys(&mut app, c, w));
        screen.events(vec![egui::Event::Text("travel".into())], |c, w| {
            draw_keys(&mut app, c, w)
        });
        assert!(screen.has("No matching entries"));
        screen.key(Key::Escape, Modifiers::NONE, |c, w| {
            draw_keys(&mut app, c, w)
        });
        assert!(app.review.is_open());
        assert!(screen.has("No further decisions"));
        screen.key(Key::Escape, Modifiers::NONE, |c, w| {
            draw_keys(&mut app, c, w)
        });
        assert!(!app.review.is_open());
        app.selection = Some(("Sample".into(), "missing".into()));
        screen.key(Key::R, Modifiers::NONE, |c, w| draw_keys(&mut app, c, w));
        screen.events(vec![], |c, w| draw_keys(&mut app, c, w));
        assert!(screen.has("All decisions"));
        screen.key(Key::Escape, Modifiers::NONE, |c, w| {
            draw_keys(&mut app, c, w)
        });
        assert!(screen.has("Search review"));
        app.actions.sample_composition();
        let draft = app.actions.composition();
        for key in [Key::Escape, Key::I, Key::R, Key::ArrowLeft] {
            screen.key(key, Modifiers::NONE, |c, w| draw_keys(&mut app, c, w));
        }
        assert!(app.review.is_open());
        assert!(screen.has("Search review"));
        assert_eq!(draft, app.actions.composition());
        assert!(screen.worker.last_args.is_none());
    }

    #[test]
    fn invitation_shortcut_and_accessible_action_open_the_selected_guest_account() {
        use egui::{Key, Modifiers};
        let mut app = Agenda {
            loaded: true,
            ..Default::default()
        };
        let mut screen = Screen::new();
        let mut row = json!({"id":"second","calendar":"Second","endpoint":"two","title":"Open studio","start":"2027-03-16T16:00:00Z","end":"2027-03-16T17:00:00Z","response":"needsAction"});
        let other = row.clone();
        row["id"] = json!("first");
        row["calendar"] = json!("First");
        row["endpoint"] = json!("one");
        row["response"] = json!("accepted");
        row["invitations"] = json!([other]);
        app.page.items = vec![serde_json::from_value(row).unwrap()];
        screen.key(Key::I, Modifiers::NONE, |c, w| draw_keys(&mut app, c, w));
        screen.events(vec![], |c, w| draw_keys(&mut app, c, w));
        assert!(screen.has("Search invitations"));
        assert!(!screen.has("Open invitation · Open studio · First"));
        screen.activate("Open invitation · Open studio · Second", |c, w| {
            draw_keys(&mut app, c, w)
        });
        assert!(!app.review.is_open());
        assert_eq!(app.filter.as_deref(), Some("two"));
        assert_eq!(
            app.selection,
            Some(("Second".to_string(), "second".to_string()))
        );
        assert!(app.nav.compact_open && screen.worker.last_args.is_none());
        screen.key(Key::R, Modifiers::SHIFT, |c, w| draw_keys(&mut app, c, w));
        screen.events(vec![], |c, w| draw_keys(&mut app, c, w));
        assert!(screen.has("Search review"));
    }
    #[test]
    fn choosing_an_event_displays_the_whole_guest_list_notes_and_files_without_expansion() {
        let today = Local::now().date_naive();
        let mut agenda = Agenda::default();
        agenda.open_today(&json!({"local_workers":[{"kind":"paired"}]}));
        agenda.requested = format!("false-true-false-{today}-1");
        let events=["First","Second"].map(|title|json!({"id":title,"title":title,"calendar":"Team","endpoint":"team","all_day":true,"start":today.to_string(),"end":(today+Days::new(1)).to_string(),"details":{"organizer":"Chair","guests":[{"name":"Guest","response":"accepted"},{"name":"Invitee","response":"tentative"},{"name":"Remote","response":"declined"},{"name":"Pending","response":"needsAction"}],"notes":format!("Notes for {title}"),"files":[{"name":"Guide.pdf","url":"https://example.org/guide"}]}}));
        let request = agenda.requested.clone();
        agenda.accept(
            &request,
            Ok(json!({"from":today.to_string(),"days":1,"invented":false,"items":events})),
        );
        let mut screen = Screen::new();
        screen.frame(None, |ui, _| view::style(ui.ctx()));
        for _ in 0..2 {
            screen.frame(None, |ui, w| agenda.ui(ui, w, false, true));
        }
        assert!(screen.has("Notes for First"));
        assert!(screen.has("Guide.pdf"));
        for text in ["Guest", "Going", "Maybe", "Declined", "Awaiting reply"] {
            assert!(screen.has(text), "{text}");
        }
        screen.frame(Some("All day Second Team"), |ui, w| {
            agenda.ui(ui, w, false, true)
        });
        assert!(screen.has("Notes for Second"));
        assert!(!screen.has("Notes for First"));
        assert!(matches_query(&agenda.page.items[1], "PENDING"));
        assert!(matches_query(&agenda.page.items[1], "guide.pdf"));
        assert!(!matches_query(&agenda.page.items[1], "unknown person"));
        assert!(screen.worker.pending.is_empty());
        agenda.error = Some("Access denied".into());
        agenda.last_read = Some(Instant::now() - Duration::from_secs(301));
        screen.frame(None, |ui, w| agenda.ui(ui, w, false, true));
        assert!(screen.has("Retry calendar"));
        assert!(screen.worker.pending.is_empty());
    }
}
