//! Time, injectable so the loops can be tested without real sleeps.

use std::time::Duration;

pub trait Clock: Send + Sync {
    /// Seconds since the Unix epoch.
    fn now(&self) -> i64;
    fn sleep(&self, duration: Duration);
}

/// The real clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// `HH:MM` in the machine's local time zone; UTC if the zone is unknown.
// The conversion is a no-op where the C time type is 64 bits, and needed
// where it is 32.
#[allow(clippy::useless_conversion)]
pub fn local_hhmm(at: i64) -> String {
    // The C time type is left for the compiler to infer from
    // `localtime_r`: libc deprecates naming it on musl, where its width
    // changes. A time that does not fit falls back to UTC.
    let tm = at.try_into().ok().and_then(|time| {
        // SAFETY: `localtime_r` reads `time` and writes only into `tm`, a
        // plain C struct for which all-zero bytes are a valid value.
        unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            (!libc::localtime_r(&time, &mut tm).is_null()).then_some(tm)
        }
    });
    match tm {
        Some(tm) => format!("{:02}:{:02}", tm.tm_hour, tm.tm_min),
        None => roam_reconcile::freshness::hhmm_utc(at),
    }
}

/// A moment's local calendar date and time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Local {
    pub year: i64,
    /// 1 to 12.
    pub month: u32,
    pub day: u32,
    /// 0 is Sunday.
    pub weekday: u32,
    pub hour: u32,
    pub minute: u32,
}

impl Local {
    /// `at` in the machine's time zone; UTC if the zone is unknown.
    #[allow(clippy::useless_conversion)]
    pub fn of(at: i64) -> Local {
        let tm = at.try_into().ok().and_then(|time| {
            // SAFETY: as in `local_hhmm`.
            unsafe {
                let mut tm: libc::tm = std::mem::zeroed();
                (!libc::localtime_r(&time, &mut tm).is_null()).then_some(tm)
            }
        });
        match tm {
            Some(tm) => Local {
                year: i64::from(tm.tm_year) + 1900,
                month: u32::try_from(tm.tm_mon + 1).unwrap_or(1),
                day: u32::try_from(tm.tm_mday).unwrap_or(1),
                weekday: u32::try_from(tm.tm_wday).unwrap_or(0),
                hour: u32::try_from(tm.tm_hour).unwrap_or(0),
                minute: u32::try_from(tm.tm_min).unwrap_or(0),
            },
            None => Local::utc(at),
        }
    }

    /// `at` in UTC.
    pub fn utc(at: i64) -> Local {
        let days = at.div_euclid(86_400);
        let secs = at.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        Local {
            year,
            month,
            day,
            weekday: u32::try_from((days + 4).rem_euclid(7)).unwrap_or(0),
            hour: u32::try_from(secs / 3600).unwrap_or(0),
            minute: u32::try_from(secs % 3600 / 60).unwrap_or(0),
        }
    }

    /// Days since 1970-01-01 of this date, for counting calendar days.
    fn day_number(&self) -> i64 {
        days_from_civil(self.year, self.month, self.day)
    }
}

/// When `at` was, as roam shows it everywhere, seen from `now`: `16:53`
/// today, `yesterday 16:19`, `Mon 16:19` within the week, `26 Oct 13:32`
/// this year, `26 Oct 2025` before. Found on a real machine: a bare `HH:MM`
/// read as today for events days old.
pub fn when(now: Local, at: Local) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let time = format!("{:02}:{:02}", at.hour, at.minute);
    let month = MONTHS[(at.month.clamp(1, 12) - 1) as usize];
    match now.day_number() - at.day_number() {
        0 => time,
        1 => format!("yesterday {time}"),
        2..=6 => format!("{} {time}", DAYS[(at.weekday % 7) as usize]),
        _ if at.year == now.year => format!("{} {month} {time}", at.day),
        _ => format!("{} {month} {}", at.day, at.year),
    }
}

/// [`when`] for `at` in this machine's time zone, seen from now.
pub fn local_when(at: i64) -> String {
    when(Local::of(SystemClock.now()), Local::of(at))
}

/// The day heading of `at` seen from `now`: `today`, `yesterday`,
/// `Monday 7 Dec`, or `26 Oct 2025` in another year.
pub fn day_heading(now: Local, at: Local) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    let month = MONTHS[(at.month.clamp(1, 12) - 1) as usize];
    match now.day_number() - at.day_number() {
        0 => "today".to_string(),
        1 => "yesterday".to_string(),
        _ if at.year == now.year => {
            format!("{} {} {month}", DAYS[(at.weekday % 7) as usize], at.day)
        }
        _ => format!("{} {month} {}", at.day, at.year),
    }
}

/// Howard Hinnant's algorithms: days since 1970-01-01 ↔ civil date.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// `3d`, `5h`, `12m` or `now`: how long ago `at` was.
pub fn age(now: i64, at: i64) -> String {
    let secs = now.saturating_sub(at).max(0);
    if secs >= 86_400 {
        format!("{}d", secs / 86_400)
    } else if secs >= 3600 {
        format!("{}h", secs / 3600)
    } else if secs >= 60 {
        format!("{}m", secs / 60)
    } else {
        "now".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-09 16:53 UTC, a Wednesday.
    const NOW: i64 = 1_796_835_180;

    #[test]
    fn utc_dates() {
        let now = Local::utc(NOW);
        assert_eq!(
            (
                now.year,
                now.month,
                now.day,
                now.weekday,
                now.hour,
                now.minute
            ),
            (2026, 12, 9, 3, 16, 53)
        );
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
    }

    #[test]
    fn when_reads_like_a_person_would_say_it() {
        let now = Local::utc(NOW);
        let at = |secs_ago: i64| when(now, Local::utc(NOW - secs_ago));
        assert_eq!(at(0), "16:53");
        assert_eq!(at(16 * 3600), "00:53");
        assert_eq!(at(17 * 3600), "yesterday 23:53");
        assert_eq!(at(2 * 86_400), "Mon 16:53");
        assert_eq!(at(6 * 86_400), "Thu 16:53");
        assert_eq!(at(7 * 86_400), "2 Dec 16:53");
        assert_eq!(at(365 * 86_400), "9 Dec 2025");
        let heading = |secs_ago: i64| day_heading(now, Local::utc(NOW - secs_ago));
        assert_eq!(heading(0), "today");
        assert_eq!(heading(86_400), "yesterday");
        assert_eq!(heading(2 * 86_400), "Monday 7 Dec");
        assert_eq!(heading(400 * 86_400), "4 Nov 2025");
    }
}
