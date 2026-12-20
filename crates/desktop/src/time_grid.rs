//! A single timeline for Day and Week, including the empty parts of the day.
use super::*;

const HOUR: f32 = 76.;
const GUTTER: f32 = 64.;
const TOP: f32 = 13.;
const NOW: Color32 = Color32::from_rgb(197, 55, 47);
const NIGHT: Color32 = Color32::from_rgb(248, 250, 249);

pub(super) struct Grid<'a> {
    pub dates: &'a [Axis],
    pub events: &'a [&'a Event],
    pub names: &'a BTreeMap<String, String>,
    pub selected: Option<&'a Key>,
    pub now: Option<DateTime<Tz>>,
    pub comparison: Option<Tz>,
    pub window: Option<(DateTime<Tz>, DateTime<Tz>)>,
    pub create: bool,
    pub work: [u32; 2],
    pub jump: bool,
    pub find_event: bool,
}
pub(super) enum Action {
    Select(Key),
    Create(DateTime<Tz>, DateTime<Tz>),
    Day(NaiveDate),
}

fn paint_label(p: &egui::Painter, r: Rect, text: &str, font: FontId, color: Color32) {
    if !r.is_positive() {
        return;
    }
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap.max_width = r.width();
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let line = p.layout_job(job);
    p.galley(
        pos2(r.left(), r.center().y - line.size().y * 0.5),
        line,
        color,
    );
}

fn hm(t: DateTime<Tz>) -> String {
    if t.minute() == 0 {
        t.format("%-I %p").to_string()
    } else {
        t.format("%-I:%M %p").to_string()
    }
}
fn moment(t: DateTime<Tz>) -> String {
    t.format("%-I:%M %p").to_string()
}

impl Grid<'_> {
    fn event(&self, ui: &mut Ui, rect: Rect, span: &Span<'_>, axis: Axis) -> egui::Response {
        let e = span.event;
        let at = axis.at(span.start);
        let start = if e.all_day {
            "All day".into()
        } else {
            moment(at)
        };
        let identifier = key(e);
        let chosen = self.selected == Some(&identifier);
        let response = ui.interact(
            rect,
            ui.id().with((axis.date, &identifier, span.start)),
            Sense::click(),
        );
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Button,
                true,
                format!("{start} {} {}", e.title, e.calendar),
            )
        });
        if ui.is_rect_visible(rect) {
            let (bg, fg) = ink(e, self.names);
            let p = ui.painter_at(rect);
            let soft = e.busy == Some(false) || e.response.as_deref() == Some("declined");
            let bg = if soft { WHITE } else { bg };
            let radius = 6.0_f32.min(rect.height() * 0.25);
            p.rect_filled(rect, radius, bg);
            if chosen || response.hovered() || response.has_focus() || soft {
                p.rect_stroke(
                    rect,
                    radius,
                    Stroke::new(
                        if chosen || response.has_focus() {
                            1.6_f32
                        } else {
                            1.0_f32
                        },
                        fg,
                    ),
                    egui::StrokeKind::Inside,
                );
            }
            let stripe = rect.shrink2(vec2(0., 1.));
            p.rect_filled(
                Rect::from_min_max(
                    stripe.min,
                    pos2((stripe.left() + 4.).min(rect.right()), stripe.bottom()),
                ),
                radius,
                fg,
            );
            let text = rect.shrink2(vec2(9., 0.));
            let h = text.height();
            let detail = h >= 39. && !e.all_day;
            let single = !detail && !e.all_day && text.width() > 210.;
            let line = if detail {
                Rect::from_min_size(text.min + vec2(0., 2.), vec2(text.width(), 19.))
            } else {
                text
            };
            let mut line_title = line;
            if single {
                let mut time = line;
                time.set_width(71.);
                paint_label(&p, time, &start, FontId::proportional(12.), fg);
                line_title.min.x += 72.;
            }
            let title = if e.response.as_deref() == Some("declined") {
                format!("Declined · {}", e.title)
            } else if e.busy == Some(false) {
                format!("Free · {}", e.title)
            } else {
                e.title.clone()
            };
            if rect.height() >= 10. {
                paint_label(
                    &p,
                    line_title,
                    &title,
                    FontId::new(if h < 17. { 11. } else { 13.5 }, view::semibold()),
                    INK,
                );
            }
            if detail {
                let mut subline = line.translate(vec2(0., 18.));
                let stop = axis.at(span.end);
                let mut caption = if text.width() > 116. {
                    format!("{start} – {}", moment(stop))
                } else {
                    start
                };
                if text.width() > 240. {
                    caption.push_str(&format!("   ·   {}", label(&e.calendar)));
                }
                paint_label(&p, subline, &caption, FontId::proportional(12.), fg);
                if h >= 59. {
                    subline = subline.translate(vec2(0., 17.));
                    let location = e
                        .location
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| if e.video.is_some() { "Video call" } else { "" });
                    paint_label(&p, subline, location, FontId::proportional(12.), fg);
                }
            }
        }
        let stamp = when(e, axis.start.timezone());
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(format!("{}\n{}\n{}", e.title, stamp, e.calendar))
    }

    fn scroll_target(&self, spans: &[Vec<Span<'_>>]) -> u32 {
        let selected = spans
            .iter()
            .flatten()
            .find(|s| !s.event.all_day && self.selected == Some(&key(s.event)))
            .map(|s| s.start);
        if self.find_event
            && let Some(m) = selected
        {
            return m;
        }
        if let Some(now) = self.now
            && let Some(day) = self.dates.iter().find(|a| a.date == now.date_naive())
        {
            return (now - day.start).num_minutes().max(0) as u32;
        }
        let first = spans
            .iter()
            .flatten()
            .filter(|s| !s.event.all_day)
            .map(|s| s.start)
            .min();
        first.unwrap_or(9 * 60)
    }

    pub(super) fn show(&self, ui: &mut Ui) -> Option<Action> {
        let mut action = None;
        let cols: Vec<_> = self
            .dates
            .iter()
            .map(|d| on_date(*d, self.events))
            .collect();
        let all = cols
            .iter()
            .map(|c| c.iter().take_while(|s| s.event.all_day).count())
            .max()
            .unwrap_or(0);
        let multi = cols.len() > 1;
        let gutter = GUTTER * if self.comparison.is_some() { 2. } else { 1. };
        let width = (ui.available_width() - gutter - 10.).max(cols.len() as f32 * 95.);
        let col = width / (cols.len() as f32);
        let base = width + gutter;
        let tz = self.dates[0].start.timezone();
        let salt = ("hourly", self.dates[0].date, cols.len(), tz.name());
        let max_minutes = self.dates.iter().map(|a| a.minutes()).max().unwrap_or(1440);
        let grid_height = TOP * 2. + max_minutes as f32 * HOUR / 60.;
        let target = self.scroll_target(&cols) as f32 * HOUR / 60.;
        egui::ScrollArea::horizontal()
            .id_salt(("week-pan", salt))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_min_width(base);
                let (r, _) = ui
                    .allocate_exact_size(vec2(base, if multi { 36. } else { 23. }), Sense::hover());
                let p = ui.painter_at(r);
                for (i, zone) in [Some(tz), self.comparison]
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    let right = r.left() + gutter - i as f32 * GUTTER;
                    let mid = self.dates[0].at(720).with_timezone(&zone);
                    let cap = mid.format("%Z").to_string();
                    p.text(
                        pos2(right - 10., r.center().y),
                        Align2::RIGHT_CENTER,
                        cap,
                        FontId::new(11., view::semibold()),
                        if i == 0 { PINE } else { MUTED },
                    );
                }
                for (i, d) in self.dates.iter().enumerate() {
                    let x = r.left() + gutter + i as f32 * col;
                    let day_rect = Rect::from_min_size(pos2(x, r.top()), vec2(col, r.height()));
                    if multi {
                        let today = self.now.is_some_and(|t| t.date_naive() == d.date);
                        let hit = ui.interact(
                            day_rect,
                            ui.id().with(("weekday", d.date)),
                            Sense::click(),
                        );
                        let caption = d.date.format("%a  %-d").to_string();
                        hit.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &caption)
                        });
                        if today || hit.hovered() || hit.has_focus() {
                            p.rect_filled(day_rect.shrink(2.), 6., WASH);
                        }
                        p.text(
                            day_rect.center(),
                            Align2::CENTER_CENTER,
                            caption,
                            FontId::new(14., view::semibold()),
                            if today { PINE } else { INK },
                        );
                        if hit
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            action = Some(Action::Day(d.date));
                        }
                    } else {
                        let mut s = if let Some(z) = self.comparison {
                            format!("{}   /   {}", zones::title(tz), zones::title(z))
                        } else {
                            zones::title(tz)
                        };
                        if d.minutes() != 1440 {
                            s.push_str("   ·   Clock change");
                        }
                        paint_label(
                            &p,
                            day_rect.shrink2(vec2(6., 0.)),
                            &s,
                            FontId::proportional(12.),
                            MUTED,
                        );
                    }
                }
                if all > 0 {
                    ScrollArea::vertical()
                        .id_salt(("all-day", salt))
                        .max_height((ui.available_height() * 0.30).max(36.))
                        .show(ui, |ui| {
                            let (r, _) = ui
                                .allocate_exact_size(vec2(base, all as f32 * 27.), Sense::hover());
                            ui.painter().text(
                                pos2(r.left() + gutter - 10., r.top() + 12.),
                                Align2::RIGHT_CENTER,
                                "All day",
                                FontId::proportional(12.),
                                MUTED,
                            );
                            for (i, c) in cols.iter().enumerate() {
                                for (j, s) in c.iter().take_while(|s| s.event.all_day).enumerate() {
                                    let rect = Rect::from_min_size(
                                        r.min + vec2(gutter + i as f32 * col + 2., j as f32 * 27.),
                                        vec2(col - 4., 25.),
                                    );
                                    if self.event(ui, rect, s, self.dates[i]).clicked() {
                                        action = Some(Action::Select(key(s.event)));
                                    }
                                }
                            }
                        });
                }
                let mut scroll = ScrollArea::vertical()
                    .id_salt(("timed", salt))
                    .auto_shrink([false, false]);
                if self.jump {
                    let h = ui.available_height();
                    scroll = scroll.vertical_scroll_offset(
                        (target - h * 0.26).clamp(0., (grid_height - h).max(0.)),
                    );
                }
                scroll.show(ui, |ui| {
                    let (canvas, _) =
                        ui.allocate_exact_size(vec2(base, grid_height), Sense::hover());
                    for (i, (axis, entries)) in self.dates.iter().zip(&cols).enumerate() {
                        let left = canvas.left() + gutter + i as f32 * col;
                        let timed = &entries[entries.partition_point(|s| s.event.all_day)..];
                        let r = Rect::from_min_size(
                            pos2(left, canvas.top() + TOP),
                            vec2(col, axis.minutes() as f32 * HOUR / 60.),
                        );
                        if let Some(a) = self.column(ui, r, *axis, i, timed) {
                            action = Some(a);
                        }
                    }
                });
            });
        action
    }

    fn column(
        &self,
        ui: &mut Ui,
        r: Rect,
        axis: Axis,
        index: usize,
        entries: &[Span<'_>],
    ) -> Option<Action> {
        let p = ui.painter();
        let y = |m: u32| r.top() + m as f32 * HOUR / 60.;
        let minutes = axis.minutes();
        let this_now = self.now.filter(|t| axis.start <= *t && *t < axis.end);
        let red = this_now.map(|t| (t - axis.start).num_seconds() as f32 / 3600. * HOUR + r.top());
        let left = r.left();
        let right = r.right();
        let (lo, hi) = match self.window {
            Some((a, b)) => (
                (a - axis.start).num_minutes().clamp(0, minutes.into()) as u32,
                (b - axis.start).num_minutes().clamp(0, minutes.into()) as u32,
            ),
            None => (0, minutes),
        };
        let mut prev_offset = None;
        let first = self.dates[0];
        for m in (0..=minutes).step_by(60) {
            let t = axis.at(m);
            let row = y(m);
            let row_end = y((m + 60).min(minutes));
            if row_end < ui.clip_rect().top() || row > ui.clip_rect().bottom() {
                continue;
            }
            if !(self.work[0]..self.work[1]).contains(&t.hour()) {
                p.rect_filled(Rect::from_x_y_ranges(r.x_range(), row..=row_end), 0., NIGHT);
            }
            p.hline(r.x_range(), row, Stroke::new(1.0_f32, EDGE));
            if m + 30 < minutes {
                p.hline(
                    r.x_range(),
                    y(m + 30),
                    Stroke::new(0.6_f32, Color32::from_rgb(232, 237, 235)),
                );
            }
            if index == 0 && red.is_none_or(|ny| (ny - row).abs() > 13.) {
                for (j, z) in [Some(t.timezone()), self.comparison]
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    let other = t.with_timezone(&z);
                    let lbl = if other.date_naive() != axis.date && j > 0 && m == 0 {
                        other.format("%a %-I%p").to_string()
                    } else {
                        hm(other)
                    };
                    p.text(
                        pos2(left - 9. - j as f32 * GUTTER, row),
                        Align2::RIGHT_CENTER,
                        lbl,
                        FontId::proportional(11.5),
                        if j == 0 { INK } else { MUTED },
                    );
                }
            }
            let tag = t.format("%Z").to_string();
            if (prev_offset.as_ref().is_some_and(|o| o != &tag)
                || (index > 0 && t.time() != first.at(m).time()))
                && m < minutes
            {
                p.text(
                    pos2(right - 4., row + 8.),
                    Align2::RIGHT_CENTER,
                    format!("{} {}", hm(t), tag),
                    FontId::proportional(10.),
                    MUTED,
                );
            }
            prev_offset = Some(tag);
        }
        p.vline(left, r.y_range(), Stroke::new(1.0_f32, EDGE));
        for (a, b) in [(0, lo), (hi, minutes)] {
            if a >= b {
                continue;
            }
            let unavailable = Rect::from_x_y_ranges(r.x_range(), y(a)..=y(b));
            p.rect_filled(unavailable, 0., Color32::from_rgb(234, 235, 235));
            p.with_clip_rect(unavailable.intersect(ui.clip_rect()))
                .text(
                    unavailable.center(),
                    Align2::CENTER_CENTER,
                    "Read only",
                    FontId::proportional(12.),
                    MUTED,
                );
        }
        let mut click = None;
        if self.create && hi > lo {
            let hit = ui.interact(
                r,
                ui.id().with(("new-at", axis.date)),
                Sense::click_and_drag(),
            );
            hit.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Button,
                    true,
                    format!("New event on {}", axis.date),
                )
            });
            let drag = hit.dragged() || hit.drag_stopped();
            let pointer = ui.input(|i| (i.pointer.press_origin(), i.pointer.interact_pos()));
            let minute = |y: f32| (((y - r.top()) * 60. / HOUR) as u32).min(minutes);
            // egui clears press_origin in the release frame. Keep the original
            // minute, rather than a screen coordinate, across scroll and release.
            let origin_id = hit.id.with("press-minute");
            if hit.is_pointer_button_down_on()
                && let Some(start) = pointer.0
            {
                ui.data_mut(|data| data.insert_temp(origin_id, minute(start.y)));
            }
            let active = ui.data(|data| data.get_temp::<u32>(origin_id));
            if hit.drag_stopped() || hit.clicked() {
                ui.data_mut(|data| data.remove::<u32>(origin_id));
            }
            if (hit.hovered() || hit.clicked() || drag)
                && let Some(point) = pointer.1
            {
                let origin = if drag {
                    active.unwrap_or_else(|| minute(point.y))
                } else {
                    minute(point.y)
                };
                if let Some((a, b)) =
                    free_span(entries, lo, hi, origin, drag.then(|| minute(point.y)))
                {
                    let slot = Rect::from_x_y_ranges(r.x_range(), y(a)..=y(b)).shrink(1.);
                    let (start, end) = (axis.at(a), axis.at(b));
                    ui.painter().rect_filled(slot, 5., WASH);
                    ui.painter_at(slot).text(
                        slot.center(),
                        Align2::CENTER_CENTER,
                        format!("{} – {}", moment(start), moment(end)),
                        FontId::new(12., view::semibold()),
                        PINE,
                    );
                    if hit.clicked() || hit.drag_stopped() {
                        click = Some(Action::Create(start, end));
                    }
                }
            } else if hit.clicked()
                && let Some((a, b)) = (lo..hi)
                    .step_by(15)
                    .find_map(|m| free_span(entries, lo, hi, m, None))
            {
                click = Some(Action::Create(axis.at(a), axis.at(b)));
            }
        }
        for (s, lane, count) in lanes(entries) {
            let w = r.width() / count as f32;
            let x = left + w * lane as f32;
            let pad = (w * 0.08).min(2.);
            let h = (y(s.end) - y(s.start) - 1.5).max(1.);
            let rect = Rect::from_min_size(pos2(x + pad, y(s.start) + 0.5), vec2(w - pad * 2., h));
            if self.event(ui, rect, &s, axis).clicked() {
                click = Some(Action::Select(key(s.event)));
            }
        }
        if let (Some(now), Some(ny)) = (this_now, red) {
            let p = ui.painter();
            p.hline(r.x_range(), ny, Stroke::new(1.5_f32, NOW));
            p.circle_filled(pos2(left, ny), 4., NOW);
            let anchor = if index == 0 { left - 35. } else { left + 35. };
            let tag = Rect::from_center_size(pos2(anchor, ny), vec2(58., 19.));
            p.rect_filled(tag, 5., NOW);
            p.text(
                tag.center(),
                Align2::CENTER_CENTER,
                moment(now),
                FontId::new(11., view::semibold()),
                WHITE,
            );
            if index == 0
                && let Some(z) = self.comparison
            {
                p.text(
                    pos2(left - GUTTER - 7., ny),
                    Align2::RIGHT_CENTER,
                    moment(now.with_timezone(&z)),
                    FontId::proportional(11.),
                    NOW,
                );
            }
        }
        click
    }
}

fn free_span(
    entries: &[Span<'_>],
    lo: u32,
    hi: u32,
    minute: u32,
    drag: Option<u32>,
) -> Option<(u32, u32)> {
    let point = drag.unwrap_or(minute);
    let start = point.min(minute) / 15 * 15;
    let end = if drag.is_some() {
        (point.max(minute).div_ceil(15) * 15).max(start + 15)
    } else {
        start + 30
    };
    (start >= lo && end <= hi && entries.iter().all(|s| s.end <= start || s.start >= end))
        .then_some((start, end))
}

pub(super) fn month(
    ui: &mut Ui,
    dates: &[Axis],
    events: &[&Event],
    names: &BTreeMap<String, String>,
    anchor: NaiveDate,
    selected: Option<&Key>,
    today: Option<NaiveDate>,
) -> Option<Action> {
    let mut action = None;
    let width = ((ui.available_width() - 12.) / 7.).floor().max(106.);
    let height = ((ui.available_height() - 34.) / (dates.len() / 7) as f32)
        .floor()
        .max(110.);
    ScrollArea::both()
        .id_salt(("month", anchor.year(), anchor.month()))
        .show(ui, |ui| {
            let (r, _) = ui.allocate_exact_size(
                vec2(width * 7., height * (dates.len() / 7) as f32 + 26.),
                Sense::hover(),
            );
            for (i, axis) in dates.iter().enumerate() {
                let d = axis.date;
                let corner = r.min + vec2(width * (i % 7) as f32, height * (i / 7) as f32 + 26.);
                if i < 7 {
                    ui.painter().text(
                        corner + vec2(8., -13.),
                        Align2::LEFT_CENTER,
                        d.format("%a").to_string(),
                        FontId::new(13., view::semibold()),
                        MUTED,
                    );
                }
                let bounds = Rect::from_min_size(corner, vec2(width, height));
                let mut cell = sub(
                    ui,
                    bounds.shrink(0.6),
                    ("month-day", d),
                    if Some(d) == today {
                        WASH
                    } else if d.month() != anchor.month() {
                        PAPER
                    } else {
                        WHITE
                    },
                    vec2(3., 2.),
                );
                ui.painter().rect_stroke(
                    bounds,
                    0.,
                    Stroke::new(0.5_f32, EDGE),
                    egui::StrokeKind::Inside,
                );
                // Keep the date, appointments and overflow control inside the same cell.
                let row_height = 22.;
                cell.spacing_mut().interact_size.y = row_height;
                cell.spacing_mut().item_spacing.y = 2.;
                cell.spacing_mut().button_padding = vec2(4., 1.);
                let hits = on_date(*axis, events);
                let caption = if d.day() == 1 {
                    d.format("%b %-d").to_string()
                } else {
                    d.day().to_string()
                };
                let button = cell.add(Button::selectable(d == anchor, caption));
                button.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Button,
                        true,
                        d.format("%A, %B %-d, %Y").to_string(),
                    )
                });
                if button.clicked() {
                    action = Some(Action::Day(d));
                }
                let gap = cell.spacing().item_spacing.y;
                let max = ((cell.available_height() + gap) / (row_height + gap))
                    .floor()
                    .max(1.) as usize;
                for (j, s) in hits.iter().enumerate() {
                    if j + 1 == max && hits.len() > max {
                        let remaining = hits.len() - j;
                        let more = cell.small_button(format!("+ {remaining} more"));
                        more.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::WidgetType::Button,
                                true,
                                format!(
                                    "Show {remaining} more events on {}",
                                    d.format("%A, %B %-d, %Y")
                                ),
                            )
                        });
                        if more.clicked() {
                            action = Some(Action::Day(d));
                        }
                        break;
                    }
                    let e = s.event;
                    let (bg, fg) = ink(e, names);
                    let time = if e.all_day {
                        "All day".into()
                    } else {
                        hm(axis.at(s.start))
                    };
                    let label = format!("{time}  {}", e.title);
                    let row = cell.add_sized(
                        [cell.available_width(), row_height],
                        Button::new(RichText::new(&label).size(12.).color(fg))
                            .fill(bg)
                            .selected(selected == Some(&key(e)))
                            .truncate(),
                    );
                    row.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::Button,
                            true,
                            format!("{d} {label} {}", e.calendar),
                        )
                    });
                    if row
                        .on_hover_text(format!("{label} · {}", e.calendar))
                        .clicked()
                    {
                        action = Some(Action::Select(key(e)));
                    }
                }
            }
        });
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_ui::Screen;

    #[test]
    fn dragged_slots_and_calendar_weeks() {
        assert_eq!(free_span(&[], 0, 1440, 651, 590.into()), Some((585, 660)));
        assert_eq!(free_span(&[], 0, 1440, 1430, None), None);
        assert_eq!(
            month_range("2027-05-20".parse().unwrap()),
            ("2027-04-26".parse().unwrap(), 42)
        );
        assert_eq!(month_range("2027-02-02".parse().unwrap()).1, 28);
    }
    #[test]
    fn releasing_a_drag_keeps_both_endpoints() {
        let dates = [Axis::new(example_date(), chrono_tz::UTC)];
        let grid = Grid {
            dates: &dates,
            events: &[],
            names: &BTreeMap::new(),
            selected: None,
            now: None,
            comparison: None,
            window: None,
            create: true,
            work: [8, 18],
            jump: false,
            find_event: false,
        };
        let ctx = egui::Context::default();
        view::style(&ctx);
        let mouse = |y: f32, pressed| egui::Event::PointerButton {
            pos: pos2(150., y),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut action = None;
        for events in [
            vec![],
            vec![
                egui::Event::PointerMoved(pos2(150., 100.)),
                mouse(100., true),
            ],
            vec![egui::Event::PointerMoved(pos2(150., 176.))],
            vec![mouse(176., false)],
        ] {
            let _ = ctx.run(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let r = Rect::from_min_size(pos2(100., 100.), vec2(200., HOUR * 24.));
                        action = grid.column(ui, r, dates[0], 0, &[]);
                    });
                },
            );
        }
        assert!(matches!(action,Some(Action::Create(a,b)) if (b-a).num_minutes()==60));
    }
    #[test]
    fn month_dates_are_accessible_and_open_a_day() {
        let date = example_date();
        let (first, count) = month_range(date);
        let dates: Vec<_> = (0..count)
            .map(|i| Axis::new(first + Days::new(i), chrono_tz::UTC))
            .collect();
        let mut screen = Screen::new();
        screen.frame(None, |ui, _| view::style(ui.ctx()));
        let mut action = None;
        for click in [None, None, Some("Tuesday, March 16, 2027")] {
            screen.frame(click, |ui, _| {
                action = month(ui, &dates, &[], &BTreeMap::new(), date, None, None)
            });
        }
        assert!(matches!(action,Some(Action::Day(d)) if d==date));
    }

    #[test]
    fn crowded_month_cell_opens_the_remaining_appointments() {
        let date = example_date();
        let (first, count) = month_range(date);
        let dates: Vec<_> = (0..count)
            .map(|i| Axis::new(first + Days::new(i), chrono_tz::UTC))
            .collect();
        let appointments: Vec<Event> = (0..7)
            .map(|i| {
                serde_json::from_value(serde_json::json!({
                    "id": format!("sample-{i}"), "calendar": "Example", "title": format!("Rehearsal {i}"),
                    "start": "2027-03-16", "end": "2027-03-17", "all_day": true
                })).unwrap()
            })
            .collect();
        let events: Vec<_> = appointments.iter().collect();
        for (height, hidden) in [(560., 5), (890., 3)] {
            let mut screen = Screen::new();
            screen.frame(None, |ui, _| view::style(ui.ctx()));
            let mut action = None;
            let label = format!("Show {hidden} more events on Tuesday, March 16, 2027");
            for click in [None, None, Some(label.as_str())] {
                screen.frame(click, |ui, _| {
                    let rect = Rect::from_min_size(ui.next_widget_position(), vec2(940., height));
                    let mut calendar = ui.new_child(UiBuilder::new().max_rect(rect));
                    action = month(
                        &mut calendar,
                        &dates,
                        &events,
                        &BTreeMap::new(),
                        date,
                        None,
                        None,
                    );
                });
            }
            assert!(screen.has(&format!("Rehearsal {}", 6 - hidden)));
            assert!(!screen.has(&format!("Rehearsal {}", 7 - hidden)));
            assert!(matches!(action, Some(Action::Day(day)) if day == date));
            assert!(screen.worker.pending.is_empty());
        }
    }

    #[test]
    fn today_scrolls_to_now_even_without_events_and_week_exposes_each_day() {
        let z = chrono_tz::America::New_York;
        let dates: Vec<_> = (0..7)
            .map(|i| Axis::new(example_date() + Days::new(i), z))
            .collect();
        let names = BTreeMap::new();
        let mut grid = Grid {
            dates: &dates,
            events: &[],
            names: &names,
            selected: None,
            now: Some(dates[0].at(615)),
            comparison: Some(chrono_tz::Europe::London),
            window: None,
            create: false,
            work: [8, 18],
            jump: true,
            find_event: false,
        };
        assert_eq!(grid.scroll_target(&[]), 615);
        let mut screen = Screen::new();
        screen.frame(None, |ui, _| view::style(ui.ctx()));
        screen.frame(None, |ui, _| {
            grid.show(ui);
        });
        assert!(screen.has("Tue  16"));
        assert!(screen.has("Mon  22"));
        let mut clicked = None;
        screen.frame(Some("Wed  17"), |ui, _| {
            clicked = grid.show(ui);
        });
        assert!(matches!(clicked,Some(Action::Day(d)) if d==dates[1].date));
        assert!(screen.worker.pending.is_empty());
        grid.now = None;
        assert_eq!(grid.scroll_target(&[]), 540);
    }
}
