//! Times in cron's five fields, in a person's own time zone.

use chrono::{
    DateTime, Datelike, Days, Duration, LocalResult, NaiveDateTime, TimeZone, Timelike, Utc,
};
use chrono_tz::Tz;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cron {
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    weekdays: u64,
    /// Any hour: such a time follows the clock's ticking, not what it shows.
    hourly: bool,
    /// With both a day and a weekday given, either may match.
    either: bool,
}

/// One field as a set of bits.
fn field(text: &str, low: u32, high: u32) -> Option<u64> {
    let mut set = 0;
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (range, step.parse().ok().filter(|s| *s > 0)?),
            None => (part, 1),
        };
        let (from, to) = match range.split_once('-') {
            _ if range == "*" => (low, high),
            Some((a, b)) => (a.parse().ok()?, b.parse().ok()?),
            None => {
                let from: u32 = range.parse().ok()?;
                (from, if part.contains('/') { high } else { from })
            }
        };
        if from < low || to > high || from > to {
            return None;
        }
        for value in (from..=to).step_by(step) {
            set |= 1 << value;
        }
    }
    Some(set)
}

fn has(set: u64, value: u32) -> bool {
    set >> value & 1 == 1
}

impl Cron {
    pub fn parse(text: &str) -> Option<Self> {
        let fields: Vec<_> = text.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = fields[..] else {
            return None;
        };
        let mut weekdays = field(weekday, 0, 7)?;
        // Sunday is both 0 and 7.
        weekdays |= weekdays >> 7 & 1;
        Some(Self {
            minutes: field(minute, 0, 59)?,
            hours: field(hour, 0, 23)?,
            days: field(day, 1, 31)?,
            months: field(month, 1, 12)?,
            weekdays,
            hourly: hour.starts_with('*'),
            either: !day.starts_with('*') && !weekday.starts_with('*'),
        })
    }

    fn on_date(&self, at: &NaiveDateTime) -> bool {
        let day = has(self.days, at.day());
        let weekday = has(self.weekdays, at.weekday().num_days_from_sunday());
        has(self.months, at.month())
            && if self.either {
                day || weekday
            } else {
                day && weekday
            }
    }

    fn shows(&self, at: &NaiveDateTime) -> bool {
        self.on_date(at) && has(self.hours, at.hour()) && has(self.minutes, at.minute())
    }

    /// Whether it is due in this minute. When the clock goes forward, a time that is skipped is due
    /// right after; when it goes back, a time that comes twice is due the first time only.
    pub fn due(&self, zone: Tz, minute: DateTime<Utc>) -> bool {
        let now = minute.with_timezone(&zone).naive_local();
        if self.hourly {
            return self.shows(&now);
        }
        let mut skipped = (minute - Duration::minutes(1))
            .with_timezone(&zone)
            .naive_local()
            + Duration::minutes(1);
        while skipped < now {
            if self.shows(&skipped) {
                return true;
            }
            skipped += Duration::minutes(1);
        }
        let second = matches!(zone.from_local_datetime(&now),
            LocalResult::Ambiguous(_, later) if later.with_timezone(&Utc) == minute);
        self.shows(&now) && !second
    }

    /// The next time after `after`, if there is one within four years.
    pub fn next(&self, zone: Tz, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let minute = after.timestamp().div_euclid(60) * 60;
        let mut at = DateTime::from_timestamp(minute, 0)? + Duration::minutes(1);
        let end = after.checked_add_days(Days::new(1500))?;
        while at < end {
            if self.due(zone, at) {
                return Some(at);
            }
            let shown = at.with_timezone(&zone).naive_local();
            let left = i64::from(60 - shown.minute());
            at += Duration::minutes(if !self.on_date(&shown) && shown.hour() < 20 {
                // Three hours early, whatever the clock does that night.
                left + i64::from(20 - shown.hour()) * 60
            } else if has(self.hours, shown.hour()) && self.on_date(&shown) {
                1
            } else {
                left
            });
        }
        None
    }

    /// The times until `until`, at most `most`.
    pub fn upcoming(
        &self,
        zone: Tz,
        from: DateTime<Utc>,
        until: DateTime<Utc>,
        most: usize,
    ) -> Vec<i64> {
        std::iter::successors(self.next(zone, from), |at| self.next(zone, *at))
            .take_while(|at| *at <= until)
            .take(most)
            .map(|at| at.timestamp())
            .collect()
    }
}

/// The time zone of the computer Core runs on, for times that name none.
pub fn here() -> Tz {
    iana_time_zone::get_timezone()
        .ok()
        .and_then(|name| name.parse().ok())
        .unwrap_or(Tz::UTC)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono_tz::Europe::Oslo;

    fn utc(text: &str) -> DateTime<Utc> {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M")
            .unwrap()
            .and_utc()
    }
    fn next(cron: &str, after: &str) -> String {
        let cron = Cron::parse(cron).unwrap();
        cron.next(Oslo, utc(after))
            .map_or("never".into(), |t| t.format("%Y-%m-%d %H:%M").to_string())
    }

    #[test]
    fn times_match_as_people_expect() {
        // 20 December 2026 is a Sunday.
        let hit = |cron: &str, at: &str| Cron::parse(cron).unwrap().due(Tz::UTC, utc(at));
        assert!(hit("0 4 * * *", "2026-12-20 04:00"));
        assert!(!hit("0 4 * * *", "2026-12-20 04:01"));
        assert!(hit("*/15 * * * *", "2026-12-20 04:45"));
        assert!(hit("5/10 * * * *", "2026-12-20 04:25"));
        assert!(hit("0 4 * * 0", "2026-12-20 04:00"));
        assert!(hit("0 4 * * 7", "2026-12-20 04:00"));
        assert!(!hit("0 4 * * 1-5", "2026-12-20 04:00"));
        assert!(hit("0 4 1 * 0", "2026-12-20 04:00"), "either day may match");
        for bad in [
            "",
            "* * * *",
            "60 * * * *",
            "a * * * *",
            "*/0 * * * *",
            "5-1 * * * *",
            "* * 0 * *",
        ] {
            assert_eq!(Cron::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn four_in_the_morning_stays_four_in_the_morning() {
        assert_eq!(next("0 4 * * *", "2026-12-24 12:00"), "2026-12-25 03:00");
        assert_eq!(next("0 4 * * *", "2026-07-01 12:00"), "2026-07-02 02:00");
        // The clocks change on 28 March 2027.
        assert_eq!(next("0 4 * * *", "2027-03-27 04:00"), "2027-03-28 02:00");
    }

    #[test]
    fn a_skipped_hour_runs_once_and_a_repeated_one_only_once() {
        // 02:30 doesn't exist on 28 March 2027; the clock goes from 02:00 to 03:00 at 01:00 UTC.
        assert_eq!(next("30 2 * * *", "2027-03-27 12:00"), "2027-03-28 01:00");
        assert_eq!(next("30 2 * * *", "2027-03-28 01:00"), "2027-03-29 00:30");
        // 02:30 comes twice on 31 October 2027, at 00:30 and 01:30 UTC.
        assert_eq!(next("30 2 * * *", "2027-10-30 12:00"), "2027-10-31 00:30");
        assert_eq!(next("30 2 * * *", "2027-10-31 00:30"), "2027-11-01 01:30");
        // Every hour means every hour.
        assert_eq!(next("30 * * * *", "2027-10-31 00:30"), "2027-10-31 01:30");
        assert_eq!(next("0 * * * *", "2027-03-28 00:00"), "2027-03-28 01:00");
    }

    #[test]
    fn rare_times_are_found_and_impossible_ones_end() {
        assert_eq!(next("0 12 29 2 *", "2026-12-24 12:00"), "2028-02-29 11:00");
        assert_eq!(next("0 0 31 2 *", "2026-12-24 12:00"), "never");
        assert_eq!(next("0 0 1 1 *", "2026-12-24 12:00"), "2026-12-31 23:00");
        let cron = Cron::parse("0 */6 * * *").unwrap();
        let from = utc("2026-12-24 12:00");
        assert_eq!(
            cron.upcoming(Oslo, from, from + Duration::hours(24), 48)
                .len(),
            4
        );
    }
}
