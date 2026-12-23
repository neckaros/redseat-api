//! The fast scroller of a grid sorted by a date: which months its medias are in and
//! where each starts ([`Timeline`], read by `ServerCopy::timeline`), and what the
//! scroller's thumb means at a place of its track: the media to show
//! ([`Timeline::media_at`]), and the month to say beside it ([`Timeline::label_at`]).
//!
//! Each year has an equal part of the track, however many medias it holds: a year with
//! few photos is as easy to reach as one with thousands. Within a year, the medias share
//! its part. The two ends of the track are the ends of the grid.
//!
//! The index is made from the date of every media in the grid's own order, so a place in
//! it is a place in the grid, whatever its order and its filters. Medias without a date
//! have a place and no month: they are after the others from the newest, before them from
//! the oldest.

use time::Date;

use super::filter::month_label;

/// The medias of a grid by month. Made again when the grid's order, its filters or its
/// medias change.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Timeline {
    /// How many medias the grid has, those without a date included.
    pub total: u64,
    /// The years with medias, in the grid's order. Empty when no media has a date, or for
    /// a grid sorted by anything else: the track then follows the medias alone.
    pub years: Vec<TimelineYear>,
}

/// A year of a [`Timeline`]: its medias are those from `first`, `count` of them.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct TimelineYear {
    pub year: i32,
    /// The position in the grid of its first media.
    pub first: u64,
    pub count: u64,
    /// Its months with medias, in the grid's order.
    pub months: Vec<TimelineMonth>,
}

/// A month of a [`TimelineYear`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct TimelineMonth {
    /// 1 for January to 12.
    pub month: u8,
    /// The position in the grid of its first media.
    pub first: u64,
    pub count: u64,
}

/// A month, with the first ms it has and the first it has no more.
struct Span {
    year: i32,
    month: u8,
    start: i64,
    end: i64,
}

/// The month `at` (Unix ms) is in, in the app's time zone. `None` out of the calendar.
fn month_of(at: i64, day_start: &impl Fn(Date) -> Option<i64>) -> Option<Span> {
    let next = |day: Date| {
        (day.replace_day(28)
            .ok()?
            .checked_add(time::Duration::days(4)))?
        .replace_day(1)
        .ok()
    };
    let utc = time::OffsetDateTime::from_unix_timestamp(at.div_euclid(1000)).ok()?;
    let month = utc.date().replace_day(1).ok()?;
    let before = month.previous_day().and_then(|day| day.replace_day(1).ok());
    // The month in UTC, or the one beside it: no time zone is a day away.
    [Some(month), before, next(month)]
        .into_iter()
        .flatten()
        .filter_map(|month| {
            Some(Span {
                year: month.year(),
                month: month.month().into(),
                start: day_start(month)?,
                end: next(month).and_then(day_start).unwrap_or(i64::MAX),
            })
        })
        .find(|span| (span.start..span.end).contains(&at))
}

impl Timeline {
    /// From the date of each media (Unix ms), in the grid's order. `day_start` gives the
    /// first ms of a local day in the app's time zone, as for
    /// [`MediaFilter::query`](super::filter::MediaFilter::query): a month is then the
    /// user's, whatever the daylight saving of each date.
    pub fn new(dates: &[Option<i64>], day_start: impl Fn(Date) -> Option<i64>) -> Timeline {
        let mut years: Vec<TimelineYear> = Vec::new();
        // The month of the last date: the next one is most often in it too.
        let mut current: Option<Span> = None;
        for (position, date) in (0u64..).zip(dates) {
            let Some(at) = *date else { continue };
            if !(current.as_ref()).is_some_and(|span| (span.start..span.end).contains(&at)) {
                current = month_of(at, &day_start);
            }
            let Some(span) = &current else { continue };
            if years.last().is_none_or(|year| year.year != span.year) {
                years.push(TimelineYear {
                    year: span.year,
                    first: position,
                    count: 0,
                    months: Vec::new(),
                });
            }
            let Some(year) = years.last_mut() else {
                continue;
            };
            year.count += 1;
            match year.months.last_mut() {
                Some(month) if month.month == span.month => month.count += 1,
                _ => year.months.push(TimelineMonth {
                    month: span.month,
                    first: position,
                    count: 1,
                }),
            }
        }
        Timeline {
            total: dates.len() as u64,
            years,
        }
    }

    /// The position of the media to show for the thumb at `progress` of its track, 0 at
    /// the top and 1 at the bottom.
    pub fn media_at(&self, progress: f64) -> u64 {
        let progress = progress.clamp(0., 1.);
        let last = self.total.saturating_sub(1);
        if progress == 0. || progress == 1. || self.years.is_empty() {
            return (progress * last as f64).round() as u64;
        }
        let place = progress * self.years.len() as f64;
        let index = (place as usize).min(self.years.len() - 1);
        let year = &self.years[index];
        let within = (place - index as f64) * year.count.saturating_sub(1) as f64;
        (year.first + within.round() as u64).min(last)
    }

    /// [`Self::media_at`] in a grid of `columns`: the first media of its row, to scroll
    /// to.
    pub fn row_at(&self, progress: f64, columns: u32) -> u64 {
        let media = self.media_at(progress);
        media - media % u64::from(columns.max(1))
    }

    /// Where the thumb goes, 0 to 1, when the grid shows the media at `position` first. A
    /// media without a date is at the end of the track it is the nearest to, and the last
    /// media at the bottom, also when it is the only one of its year.
    pub fn progress_of(&self, position: u64) -> f64 {
        let fraction = |part: u64, of: u64| (part as f64 / of.max(1) as f64).min(1.);
        if self.years.is_empty() {
            return fraction(position, self.total.saturating_sub(1));
        }
        if position > 0 && position >= self.total.saturating_sub(1) {
            return 1.;
        }
        // The last year started, the first one before them all.
        let started = self.years.partition_point(|year| year.first <= position);
        let index = started.saturating_sub(1);
        let year = &self.years[index];
        let within = fraction(
            position.saturating_sub(year.first),
            year.count.saturating_sub(1),
        );
        (index as f64 + within) / self.years.len() as f64
    }

    /// Where each of [`Self::years`] starts on the track, 0 to 1, in their order: where an
    /// app writes it. Not [`Self::progress_of`] its first media, which is the bottom for
    /// the last media of the grid, alone in its year.
    pub fn year_starts(&self) -> Vec<f64> {
        let years = self.years.len();
        (0..years).map(|at| at as f64 / years as f64).collect()
    }

    /// The month of the media at [`Self::media_at`], as the thumb says it: "Aug 2023".
    /// `None` for a media without a date.
    pub fn label_at(&self, progress: f64) -> Option<String> {
        let position = self.media_at(progress);
        let holds = |first: u64, count: u64| (first..first + count).contains(&position);
        let year = (self.years.iter()).find(|year| holds(year.first, year.count))?;
        let month = (year.months.iter()).find(|month| holds(month.first, month.count))?;
        let month = time::Month::try_from(month.month).ok()?;
        Some(format!("{} {}", month_label(month), year.year))
    }
}

#[cfg(test)]
mod tests {
    use time::{Date, Month};

    use super::{Timeline, TimelineMonth, TimelineYear};
    use crate::app::filter::utc_day_start;

    fn at(year: i32, month: u8, day: u8) -> Option<i64> {
        let month = Month::try_from(month).unwrap();
        utc_day_start(Date::from_calendar_date(year, month, day).unwrap())
    }

    /// `count` medias of each month, in this order.
    fn dates(months: &[(i32, u8, usize)]) -> Vec<Option<i64>> {
        (months.iter())
            .flat_map(|(year, month, count)| vec![at(*year, *month, 3); *count])
            .collect()
    }

    fn timeline(months: &[(i32, u8, usize)]) -> Timeline {
        Timeline::new(&dates(months), utc_day_start)
    }

    fn close(value: f64, expected: f64) {
        assert!((value - expected).abs() < 1e-3, "{value} is not {expected}");
    }

    #[test]
    fn every_year_has_an_equal_part_and_a_place_goes_to_its_row() {
        let timeline = timeline(&[(2026, 1, 20), (2023, 1, 60), (1977, 1, 21)]);
        assert_eq!(timeline.total, 101);
        for (progress, row) in [(0., 0), (1. / 3., 20), (0.5, 48), (0.75, 84), (1., 100)] {
            assert_eq!(timeline.row_at(progress, 4), row, "{progress}");
        }
        // Dragged past an end, or a track without a height.
        assert_eq!(timeline.row_at(-3., 4), 0);
        assert_eq!(timeline.row_at(7., 4), 100);
        assert_eq!(timeline.row_at(f64::NAN, 4), 0);
        assert_eq!(timeline.row_at(0.5, 0), timeline.media_at(0.5));
    }

    #[test]
    fn a_media_goes_back_to_its_place() {
        let timeline = timeline(&[(2026, 1, 20), (2023, 1, 60), (1977, 1, 21)]);
        // Each year's first media is where the year starts.
        let starts = timeline.year_starts();
        assert_eq!(starts.len(), 3);
        for (year, start) in timeline.years.iter().zip(starts) {
            assert_eq!(timeline.media_at(start), year.first);
            close(timeline.progress_of(year.first), start);
        }
        close(timeline.progress_of(0), 0.);
        close(timeline.progress_of(20), 1. / 3.);
        close(timeline.progress_of(50), 0.5028);
        close(timeline.progress_of(100), 1.);
        // The media a place shows is at that place, but for the ends of two years, which
        // meet there.
        for position in 0..timeline.total {
            let back = timeline.media_at(timeline.progress_of(position));
            assert!(back == position || back == position + 1, "{position}");
        }
    }

    /// The only media of the last year has no way to go in its part of the track: it is
    /// the bottom all the same.
    #[test]
    fn the_last_media_alone_in_its_year_is_at_the_bottom() {
        let two = timeline(&[(2026, 1, 20), (2023, 1, 1)]);
        assert_eq!((two.media_at(1.), two.progress_of(20)), (20, 1.));
        close(two.progress_of(19), 0.5);
        // The year is still written where its part starts.
        assert_eq!(two.year_starts(), [0., 0.5]);
        assert_eq!(timeline(&[(2026, 1, 1)]).progress_of(0), 0.);
    }

    #[test]
    fn years_and_months_start_where_the_grid_has_them() {
        let timeline = timeline(&[
            (2026, 1, 2),
            (2023, 8, 6),
            (2023, 1, 5),
            (2012, 12, 3),
            (2009, 5, 4),
        ]);
        let month = |month, first, count| TimelineMonth {
            month,
            first,
            count,
        };
        let year = |year, first, count, months: &[TimelineMonth]| TimelineYear {
            year,
            first,
            count,
            months: months.to_vec(),
        };
        assert_eq!(
            timeline.years,
            [
                year(2026, 0, 2, &[month(1, 0, 2)]),
                year(2023, 2, 11, &[month(8, 2, 6), month(1, 8, 5)]),
                year(2012, 13, 3, &[month(12, 13, 3)]),
                year(2009, 16, 4, &[month(5, 16, 4)]),
            ]
        );
    }

    #[test]
    fn a_place_says_its_month() {
        let timeline = timeline(&[(2026, 1, 2), (2023, 8, 6), (2023, 1, 4)]);
        assert_eq!(timeline.label_at(0.).as_deref(), Some("Jan 2026"));
        assert_eq!(timeline.label_at(0.55).as_deref(), Some("Aug 2023"));
        assert_eq!(timeline.label_at(1.).as_deref(), Some("Jan 2023"));
    }

    /// Medias without a date keep their place, last from the newest and first from the
    /// oldest, and the ends of the track reach them.
    #[test]
    fn medias_without_a_date_shift_nothing() {
        let mut newest = dates(&[(2024, 2, 3), (2020, 7, 2)]);
        newest.extend([None; 4]);
        let mut oldest = newest.clone();
        oldest.reverse();

        let newest = Timeline::new(&newest, utc_day_start);
        assert_eq!((newest.total, newest.years.len()), (9, 2));
        assert_eq!((newest.years[1].first, newest.years[1].count), (3, 2));
        assert_eq!((newest.media_at(0.99), newest.media_at(1.)), (4, 8));
        assert_eq!(newest.label_at(1.), None);
        close(newest.progress_of(8), 1.);

        let oldest = Timeline::new(&oldest, utc_day_start);
        assert_eq!((oldest.years[0].year, oldest.years[0].first), (2020, 4));
        assert_eq!((oldest.years[1].year, oldest.years[1].first), (2024, 6));
        assert_eq!((oldest.media_at(0.), oldest.media_at(0.01)), (0, 4));
        close(oldest.progress_of(2), 0.);
    }

    #[test]
    fn a_grid_without_dates_follows_its_medias() {
        let none = Timeline::new(&[None; 101], utc_day_start);
        assert!(none.years.is_empty() && none.year_starts().is_empty());
        assert_eq!((none.media_at(0.5), none.row_at(0.5, 4)), (50, 48));
        close(none.progress_of(25), 0.25);
        assert_eq!(none.label_at(0.5), None);
        // Out of the calendar: without a month.
        assert!(
            Timeline::new(&[Some(i64::MAX)], utc_day_start)
                .years
                .is_empty()
        );
        let empty = Timeline::default();
        assert_eq!((empty.media_at(1.), empty.progress_of(0)), (0, 0.));
    }

    /// Months are the user's: a photo of the last evening of a month is in it, also when
    /// clocks changed since, or on that very night.
    #[cfg(feature = "local-time")]
    #[test]
    fn months_are_local_across_a_clock_change() {
        let zone = |name: &str| {
            let zone = jiff::tz::TimeZone::get(name).unwrap();
            move |day| crate::app::filter::day_start_in(day, zone.clone())
        };
        let ms = |t: &str| Some(t.parse::<jiff::Timestamp>().unwrap().as_millisecond());
        let months = |dates: &[Option<i64>], name: &str| -> Vec<(i32, u8, u64)> {
            let timeline = Timeline::new(dates, zone(name));
            (timeline.years.iter())
                .flat_map(|y| y.months.iter().map(|m| (y.year, m.month, m.count)))
                .collect()
        };
        // Paris: UTC+2 until 25 October 2026 at 03:00, UTC+1 after it.
        let paris = [
            ms("2026-09-30T21:59:59.999Z"), // 30 September, 23:59:59
            ms("2026-09-30T22:00:00Z"),     // 1 October, 00:00
            ms("2026-10-31T22:59:59.999Z"), // 31 October, 23:59:59
            ms("2026-10-31T23:00:00Z"),     // 1 November, 00:00
            ms("2026-12-31T23:00:00Z"),     // 1 January, 00:00
        ];
        assert_eq!(
            months(&paris, "Europe/Paris"),
            [(2026, 9, 1), (2026, 10, 2), (2026, 11, 1), (2027, 1, 1)]
        );
        // Havana's clocks go back at 01:00 on 1 November 2026: the hour from midnight
        // happens twice, in November both times.
        let havana = [
            ms("2026-11-01T03:59:59.999Z"),
            ms("2026-11-01T04:30:00Z"),
            ms("2026-11-01T05:30:00Z"),
        ];
        assert_eq!(
            months(&havana, "America/Havana"),
            [(2026, 10, 1), (2026, 11, 2)]
        );
        // The farthest zones from UTC.
        let new_year = [ms("2025-12-31T10:00:00Z")];
        assert_eq!(months(&new_year, "Pacific/Kiritimati"), [(2026, 1, 1)]);
        let first_day = [ms("2026-01-01T10:59:00Z")];
        assert_eq!(months(&first_day, "Pacific/Pago_Pago"), [(2025, 12, 1)]);
    }
}
