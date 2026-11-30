//! Month calendar for the due-date popover.
//!
//! [show] draws one month (weeks start on Monday) with a time field. A click
//! on a day returns that day at the chosen time as a [TimeSpec].

use eframe::egui::{self, RichText, Ui, vec2};
use jiff::civil::{Date, Time};

use crate::theme;
use crate::time::TimeSpec;

/// What the calendar shows and the time it applies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalendarState {
    /// First day of the month on screen.
    pub month: Date,
    /// The time a picked day gets, as typed ("09:00").
    pub time: String,
}

impl CalendarState {
    /// Open on the month of `selected` (else `today`), at its time or 09:00.
    pub fn new(today: Date, selected: Option<&TimeSpec>) -> Self {
        let civil = selected.and_then(|spec| spec.local.parse::<jiff::civil::DateTime>().ok());
        let day = civil.map_or(today, |civil| civil.date());
        let time = civil.map_or_else(
            || "09:00".to_owned(),
            |civil| format!("{:02}:{:02}", civil.hour(), civil.minute()),
        );
        Self {
            month: day.first_of_month(),
            time,
        }
    }
}

/// The days of `month`'s grid, Monday first: None pads the first and last week.
pub fn month_grid(month: Date) -> Vec<Option<Date>> {
    let first = month.first_of_month();
    let lead = first.weekday().to_monday_zero_offset() as usize;
    let mut cells: Vec<Option<Date>> = vec![None; lead];
    for day in 1..=first.days_in_month() {
        cells.push(first.with().day(day).build().ok());
    }
    while !cells.len().is_multiple_of(7) {
        cells.push(None);
    }
    cells
}

/// "9", "9:30", "09:30", "930" or "16:00" as a wall-clock time.
pub fn parse_time(text: &str) -> Option<Time> {
    let text = text.trim();
    let (hour, minute) = match text.split_once(':') {
        Some((hour, minute)) => (hour.parse().ok()?, minute.parse().ok()?),
        None if text.len() <= 2 => (text.parse().ok()?, 0),
        None if text.len() <= 4 => {
            let (hour, minute) = text.split_at(text.len() - 2);
            (hour.parse().ok()?, minute.parse().ok()?)
        }
        None => return None,
    };
    Time::new(hour, minute, 0, 0).ok()
}

/// The due value for `day` at `time` in `tz`.
pub fn due_on(day: Date, time: Time, tz: &str) -> TimeSpec {
    TimeSpec {
        local: format!("{:.0}", day.to_datetime(time)),
        tz: tz.to_owned(),
    }
}

/// Draw the calendar. Returns the picked due value when a day is clicked
/// with a valid time.
pub fn show(
    ui: &mut Ui,
    state: &mut CalendarState,
    today: Date,
    selected: Option<Date>,
    tz: &str,
) -> Option<TimeSpec> {
    let mut picked = None;
    ui.horizontal(|ui| {
        if ui
            .small_button("<")
            .on_hover_text("Previous month")
            .clicked()
            && let Ok(month) = state.month.checked_sub(jiff::Span::new().months(1))
        {
            state.month = month;
        }
        ui.label(
            RichText::new(state.month.strftime("%B %Y").to_string())
                .strong()
                .size(13.0),
        );
        if ui.small_button(">").on_hover_text("Next month").clicked()
            && let Ok(month) = state.month.checked_add(jiff::Span::new().months(1))
        {
            state.month = month;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let valid = parse_time(&state.time).is_some();
            let field = egui::TextEdit::singleline(&mut state.time)
                .desired_width(46.0)
                .hint_text("09:00");
            let field = if valid {
                field
            } else {
                field.text_color(theme::SAVE_ERROR)
            };
            ui.add(field)
                .on_hover_text("Time for the picked day (HH:MM)");
            ui.label(RichText::new("at").size(12.0).color(theme::TEXT_MUTED));
        });
    });
    let time = parse_time(&state.time);
    egui::Grid::new("rustboard.due_calendar")
        .num_columns(7)
        .spacing(vec2(2.0, 2.0))
        .min_col_width(36.0)
        .show(ui, |ui| {
            for name in ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"] {
                ui.label(RichText::new(name).size(11.0).color(theme::TEXT_MUTED));
            }
            ui.end_row();
            for (index, cell) in month_grid(state.month).into_iter().enumerate() {
                match cell {
                    None => {
                        ui.label("");
                    }
                    Some(day) => {
                        let mut text = RichText::new(day.day().to_string()).size(12.0);
                        if day < today {
                            text = text.color(theme::TEXT_MUTED);
                        }
                        if day == today {
                            text = text.strong().underline();
                        }
                        let button = egui::Button::new(text)
                            .min_size(vec2(34.0, 22.0))
                            .selected(Some(day) == selected);
                        let response = ui.add_enabled(time.is_some(), button);
                        test_probe(day, response.rect);
                        if response.clicked()
                            && let Some(time) = time
                        {
                            picked = Some(due_on(day, time, tz));
                        }
                    }
                }
                if index % 7 == 6 {
                    ui.end_row();
                }
            }
        });
    picked
}

#[cfg(test)]
thread_local! {
    static DAY_RECTS: std::cell::RefCell<Vec<(Date, egui::Rect)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Record where each day button was drawn, so UI tests can click it.
fn test_probe(_day: Date, _rect: egui::Rect) {
    #[cfg(test)]
    DAY_RECTS.with(|rects| {
        let mut rects = rects.borrow_mut();
        rects.retain(|(day, _)| *day != _day);
        rects.push((_day, _rect));
    });
}

/// The screen rect of a day button from the last frame (tests only).
#[cfg(test)]
pub fn day_rect(day: Date) -> Option<egui::Rect> {
    DAY_RECTS.with(|rects| {
        rects
            .borrow()
            .iter()
            .find(|(drawn, _)| *drawn == day)
            .map(|(_, rect)| *rect)
    })
}

/// The last drawn day button with this day of the month (tests only).
#[cfg(test)]
pub fn drawn_day(day_of_month: i8) -> Option<(Date, egui::Rect)> {
    DAY_RECTS.with(|rects| {
        rects
            .borrow()
            .iter()
            .rev()
            .find(|(day, _)| day.day() == day_of_month)
            .copied()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    #[test]
    fn the_grid_starts_on_monday_and_pads_to_whole_weeks() {
        // 1 December 2026 is a Tuesday.
        let grid = month_grid(date(2026, 12, 17));
        assert_eq!(grid[0], None);
        assert_eq!(grid[1], Some(date(2026, 12, 1)));
        assert_eq!(grid.len() % 7, 0);
        assert_eq!(grid.iter().flatten().count(), 31);
        assert_eq!(grid.iter().flatten().last(), Some(&date(2026, 12, 31)));
    }

    #[test]
    fn times_parse_in_the_usual_short_forms() {
        assert_eq!(parse_time("9"), Some(Time::constant(9, 0, 0, 0)));
        assert_eq!(parse_time("09:30"), Some(Time::constant(9, 30, 0, 0)));
        assert_eq!(parse_time("1630"), Some(Time::constant(16, 30, 0, 0)));
        assert_eq!(parse_time("25:00"), None);
        assert_eq!(parse_time("noonish"), None);
    }

    #[test]
    fn the_state_opens_on_the_current_due_month_and_time() {
        let due = TimeSpec {
            local: "2027-02-14T16:45:00".to_owned(),
            tz: "Europe/London".to_owned(),
        };
        let state = CalendarState::new(date(2026, 11, 30), Some(&due));
        assert_eq!(state.month, date(2027, 2, 1));
        assert_eq!(state.time, "16:45");
        let fresh = CalendarState::new(date(2026, 11, 30), None);
        assert_eq!(fresh.month, date(2026, 11, 1));
        assert_eq!(fresh.time, "09:00");
        let spec = due_on(
            date(2026, 12, 3),
            Time::constant(9, 0, 0, 0),
            "Europe/London",
        );
        assert_eq!(spec.local, "2026-12-03T09:00:00");
    }
}
