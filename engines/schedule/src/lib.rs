#![forbid(unsafe_code)]
//! Schedule expressions: `at(…)`, `rate(…)` and the six-field `cron(…)` of the AWS schedulers.
//! Times are UTC. Evaluation is bounded by [`LAST_YEAR`].

use time::{Date, Month, OffsetDateTime, PrimitiveDateTime, Time, Weekday};

pub const FIRST_YEAR: i32 = 1970;
pub const LAST_YEAR: i32 = 2199;
/// Longest expression read.
const MAX_LEN: usize = 256;

#[derive(Clone, Debug, PartialEq)]
pub enum Expression {
    At(OffsetDateTime),
    /// Seconds between occurrences, counted from the schedule's start.
    Rate(i64),
    Cron(Box<Cron>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cron {
    minutes: u64,
    hours: u64,
    days: Days,
    months: u64,
    years: Vec<(i32, i32, i32)>,
}

#[derive(Clone, Debug, PartialEq)]
enum Days {
    /// Day-of-month items; day-of-week is `?`.
    Month(Vec<MonthDay>),
    /// Day-of-week items; day-of-month is `?`.
    Week(Vec<WeekDay>),
}

#[derive(Clone, Debug, PartialEq)]
enum MonthDay {
    Set(u64),
    Last,
    LastWorkday,
    NearestWorkday(u8),
}

#[derive(Clone, Debug, PartialEq)]
enum WeekDay {
    /// Bits 1 (Sunday) to 7.
    Set(u64),
    Last(u8),
    Nth(u8, u8),
}

/// Parses an expression; the error says what is wrong with it.
pub fn parse(text: &str) -> Result<Expression, String> {
    if text.len() > MAX_LEN {
        return Err("the schedule expression is too long".into());
    }
    let (kind, inner) = text
        .strip_suffix(')')
        .and_then(|t| t.split_once('('))
        .ok_or_else(|| format!("invalid schedule expression {text:?}"))?;
    match kind {
        "at" => parse_time(inner).map(Expression::At),
        "rate" => parse_rate(inner).map(Expression::Rate),
        "cron" => parse_cron(inner).map(|c| Expression::Cron(Box::new(c))),
        _ => Err(format!("invalid schedule expression {text:?}")),
    }
}

/// `yyyy-mm-ddThh:mm:ss`.
pub fn parse_time(s: &str) -> Result<OffsetDateTime, String> {
    let bad = || format!("{s:?} is not a time of the form yyyy-mm-ddThh:mm:ss");
    let b = s.as_bytes();
    if b.len() != 19 || !s.is_ascii() || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' {
        return Err(bad());
    }
    if b[13] != b':' || b[16] != b':' {
        return Err(bad());
    }
    let num = |a: usize, z: usize| -> Result<u32, String> {
        let part = &s[a..z];
        if !part.bytes().all(|c| c.is_ascii_digit()) {
            return Err(bad());
        }
        part.parse().map_err(|_| bad())
    };
    let month = Month::try_from(u8::try_from(num(5, 7)?).map_err(|_| bad())?).map_err(|_| bad())?;
    let date =
        Date::from_calendar_date(num(0, 4)? as i32, month, num(8, 10)? as u8).map_err(|_| bad())?;
    let time = Time::from_hms(num(11, 13)? as u8, num(14, 16)? as u8, num(17, 19)? as u8)
        .map_err(|_| bad())?;
    Ok(PrimitiveDateTime::new(date, time).assume_utc())
}

fn parse_rate(s: &str) -> Result<i64, String> {
    let bad = || format!("invalid rate expression {s:?}: expected a positive value and a unit");
    let mut parts = s.split_ascii_whitespace();
    let (Some(value), Some(unit), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(bad());
    };
    if !value.bytes().all(|c| c.is_ascii_digit()) {
        return Err(bad());
    }
    let value: i64 = value.parse().map_err(|_| bad())?;
    let unit = match unit {
        "minute" | "minutes" => 60,
        "hour" | "hours" => 3600,
        "day" | "days" => 86400,
        _ => return Err(bad()),
    };
    // A year at most: nothing sensible is longer, and it keeps the arithmetic small.
    value
        .checked_mul(unit)
        .filter(|v| *v > 0 && *v <= 366 * 86400)
        .ok_or_else(bad)
}

const MONTHS: [&str; 12] = [
    "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
];
const DAYS: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];

fn value(s: &str, min: i32, max: i32, names: &[&str]) -> Result<i32, String> {
    let named = names
        .iter()
        .position(|n| n.eq_ignore_ascii_case(s))
        .map(|i| i as i32 + min);
    let n = match named {
        Some(n) => n,
        None if !s.is_empty() && s.len() <= 4 && s.bytes().all(|c| c.is_ascii_digit()) => {
            s.parse().map_err(|_| format!("invalid value {s:?}"))?
        }
        None => return Err(format!("invalid value {s:?}")),
    };
    if (min..=max).contains(&n) {
        Ok(n)
    } else {
        Err(format!("{n} is outside {min}-{max}"))
    }
}

/// `*`, `a`, `a-b`, each optionally `/step`: first, last, step.
fn range(item: &str, min: i32, max: i32, names: &[&str]) -> Result<(i32, i32, i32), String> {
    let (body, step) = match item.split_once('/') {
        Some((b, s)) => (b, Some(value(s, 1, max, &[])?)),
        None => (item, None),
    };
    let (first, last) = if body == "*" {
        (min, max)
    } else if let Some((a, b)) = body.split_once('-') {
        (value(a, min, max, names)?, value(b, min, max, names)?)
    } else {
        let a = value(body, min, max, names)?;
        (a, if step.is_some() { max } else { a })
    };
    if first > last {
        return Err(format!("the range {item:?} runs backwards"));
    }
    Ok((first, last, step.unwrap_or(1)))
}

fn bits(item: &str, min: i32, max: i32, names: &[&str]) -> Result<u64, String> {
    let (first, last, step) = range(item, min, max, names)?;
    Ok((first..=last)
        .step_by(step as usize)
        .fold(0, |set, n| set | 1 << n))
}

fn set(field: &str, min: i32, max: i32, names: &[&str]) -> Result<u64, String> {
    field
        .split(',')
        .try_fold(0, |acc, item| Ok(acc | bits(item, min, max, names)?))
}

fn month_day(item: &str) -> Result<MonthDay, String> {
    Ok(match item {
        "L" => MonthDay::Last,
        "LW" => MonthDay::LastWorkday,
        _ => match item.strip_suffix('W') {
            Some(d) => MonthDay::NearestWorkday(value(d, 1, 31, &[])? as u8),
            None => MonthDay::Set(bits(item, 1, 31, &[])?),
        },
    })
}

fn week_day(item: &str) -> Result<WeekDay, String> {
    if let Some((d, n)) = item.split_once('#') {
        return Ok(WeekDay::Nth(
            value(d, 1, 7, &DAYS)? as u8,
            value(n, 1, 5, &[])? as u8,
        ));
    }
    if item == "L" {
        return Ok(WeekDay::Set(1 << 7));
    }
    if let Some(d) = item.strip_suffix('L') {
        return Ok(WeekDay::Last(value(d, 1, 7, &DAYS)? as u8));
    }
    Ok(WeekDay::Set(bits(item, 1, 7, &DAYS)?))
}

fn parse_cron(s: &str) -> Result<Cron, String> {
    let f: Vec<&str> = s.split_ascii_whitespace().collect();
    let [minute, hour, dom, month, dow, year] = f[..] else {
        return Err("a cron expression has six fields".into());
    };
    let days = match (dom, dow) {
        ("?", "?") => return Err("only one of day-of-month and day-of-week may be `?`".into()),
        (dom, "?") => Days::Month(dom.split(',').map(month_day).collect::<Result<_, _>>()?),
        ("?", dow) => Days::Week(dow.split(',').map(week_day).collect::<Result<_, _>>()?),
        _ => return Err("one of day-of-month and day-of-week must be `?`".into()),
    };
    Ok(Cron {
        minutes: set(minute, 0, 59, &[])?,
        hours: set(hour, 0, 23, &[])?,
        days,
        months: set(month, 1, 12, &MONTHS)?,
        years: year
            .split(',')
            .map(|i| range(i, FIRST_YEAR, LAST_YEAR, &[]))
            .collect::<Result<_, _>>()?,
    })
}

/// 1 (Sunday) to 7.
fn weekday(d: Date) -> u8 {
    d.weekday().number_days_from_sunday() + 1
}

fn weekend(d: Date) -> bool {
    matches!(d.weekday(), Weekday::Saturday | Weekday::Sunday)
}

/// The workday nearest day `n` of `d`'s month, without leaving the month.
fn nearest_workday(d: Date, n: u8) -> Option<u8> {
    let length = d.month().length(d.year());
    let target = Date::from_calendar_date(d.year(), d.month(), n.min(length)).ok()?;
    Some(match target.weekday() {
        Weekday::Saturday if target.day() == 1 => 3,
        Weekday::Saturday => target.day() - 1,
        Weekday::Sunday if target.day() == length => target.day() - 2,
        Weekday::Sunday => target.day() + 1,
        _ => target.day(),
    })
}

impl Cron {
    fn year(&self, y: i32) -> bool {
        self.years
            .iter()
            .any(|(a, b, step)| (*a..=*b).contains(&y) && (y - a) % step == 0)
    }

    fn day(&self, d: Date) -> bool {
        let length = d.month().length(d.year());
        match &self.days {
            Days::Month(items) => items.iter().any(|i| match i {
                MonthDay::Set(s) => s & (1 << d.day()) != 0,
                MonthDay::Last => d.day() == length,
                MonthDay::LastWorkday => {
                    !weekend(d)
                        && (d.day() + 1..=length).all(|n| d.replace_day(n).is_ok_and(weekend))
                }
                MonthDay::NearestWorkday(n) => nearest_workday(d, *n) == Some(d.day()),
            }),
            Days::Week(items) => items.iter().any(|i| match i {
                WeekDay::Set(s) => s & (1 << weekday(d)) != 0,
                WeekDay::Last(w) => weekday(d) == *w && d.day() + 7 > length,
                WeekDay::Nth(w, n) => weekday(d) == *w && (d.day() - 1) / 7 + 1 == *n,
            }),
        }
    }

    /// The first occurrence at or after `from`.
    fn at_or_after(&self, from: OffsetDateTime) -> Option<OffsetDateTime> {
        let from = from.to_offset(time::UtcOffset::UTC);
        let mut date = from.date();
        let mut floor = (from.hour(), from.minute());
        if from.second() > 0 || from.nanosecond() > 0 {
            floor.1 += 1;
        }
        loop {
            let year = date.year();
            if year > LAST_YEAR {
                return None;
            }
            let next_month = if !self.year(year) {
                Some(Date::from_calendar_date(year + 1, Month::January, 1).ok()?)
            } else if self.months & (1 << u8::from(date.month())) == 0 {
                let m = date.month().next();
                let y = year + i32::from(m == Month::January);
                Some(Date::from_calendar_date(y, m, 1).ok()?)
            } else {
                None
            };
            if let Some(d) = next_month {
                date = d;
                floor = (0, 0);
                continue;
            }
            if self.day(date) {
                let found = (floor.0..24)
                    .filter(|h| self.hours & (1 << h) != 0)
                    .find_map(|h| {
                        let first = if h == floor.0 { floor.1 } else { 0 };
                        (first..60)
                            .find(|m| self.minutes & (1 << m) != 0)
                            .map(|m| (h, m))
                    });
                if let Some((h, m)) = found {
                    return Some(
                        PrimitiveDateTime::new(date, Time::from_hms(h, m, 0).ok()?).assume_utc(),
                    );
                }
            }
            date = date.next_day()?;
            floor = (0, 0);
        }
    }
}

impl Expression {
    /// The first occurrence strictly after `after` and not before `start`, which is also what a
    /// rate counts from.
    pub fn next(&self, after: OffsetDateTime, start: OffsetDateTime) -> Option<OffsetDateTime> {
        match self {
            Expression::At(t) => (*t > after).then_some(*t),
            Expression::Rate(period) => {
                if after < start {
                    return Some(start);
                }
                let passed = (after - start).whole_seconds() / period;
                start.checked_add(time::Duration::seconds((passed + 1).checked_mul(*period)?))
            }
            Expression::Cron(c) => {
                let from = if after < start {
                    start
                } else {
                    after.checked_add(time::Duration::nanoseconds(1))?
                };
                c.at_or_after(from)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> OffsetDateTime {
        parse_time(s).unwrap_or_else(|e| panic!("{e}"))
    }

    fn runs(expr: &str, from: &str, n: usize) -> Vec<String> {
        let e = parse(expr).unwrap_or_else(|e| panic!("{expr}: {e}"));
        let start = t(from);
        let mut at = start - time::Duration::seconds(1);
        (0..n)
            .map_while(|_| {
                at = e.next(at, start)?;
                Some(format!("{} {:02}:{:02}", at.date(), at.hour(), at.minute()))
            })
            .collect()
    }

    #[test]
    fn cron_fields() {
        // 2026-12-23 is a Wednesday.
        let from = "2026-12-23T10:07:00";
        assert_eq!(
            runs("cron(0/15 * * * ? *)", from, 2),
            ["2026-12-23 10:15", "2026-12-23 10:30"]
        );
        assert_eq!(
            runs("cron(30 8 ? * MON-FRI *)", from, 3),
            ["2026-12-24 08:30", "2026-12-25 08:30", "2026-12-28 08:30"]
        );
        assert_eq!(
            runs("cron(0 0 L * ? *)", from, 2),
            ["2026-12-31 00:00", "2027-01-31 00:00"]
        );
        // 2027-01-31 is a Sunday.
        assert_eq!(
            runs("cron(0 0 LW JAN ? 2027)", from, 2),
            ["2027-01-29 00:00"]
        );
        assert_eq!(
            runs("cron(0 0 1W MAY ? 2027)", from, 1),
            ["2027-05-03 00:00"]
        );
        assert_eq!(runs("cron(0 9 ? JAN 2#1 *)", from, 1), ["2027-01-04 09:00"]);
        assert_eq!(runs("cron(0 9 ? JAN 6L *)", from, 1), ["2027-01-29 09:00"]);
        assert_eq!(runs("cron(0 0 29 FEB ? *)", from, 1), ["2028-02-29 00:00"]);
        assert!(runs("cron(0 0 30 FEB ? *)", from, 1).is_empty());
    }

    #[test]
    fn rate_and_at() {
        let from = "2026-01-01T00:00:00";
        assert_eq!(
            runs("rate(5 minutes)", from, 3),
            ["2026-01-01 00:00", "2026-01-01 00:05", "2026-01-01 00:10"]
        );
        assert_eq!(
            runs("at(2026-01-02T03:04:05)", from, 3),
            ["2026-01-02 03:04"]
        );
    }

    #[test]
    fn refused() {
        for bad in [
            "",
            "rate()",
            "rate(0 minutes)",
            "rate(1 week)",
            "rate(99999999999999999999 days)",
            "cron(* * * * * *)",
            "cron(* * ? * ? *)",
            "cron(60 * * * ? *)",
            "cron(*/0 * * * ? *)",
            "cron(5-1 * * * ? *)",
            "cron(* * * * ? 3000)",
            "cron(* * * ? *)",
            "at(2026-13-01T00:00:00)",
            "at(2026-01-01)",
            "every(1 day)",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert!(parse(&format!("cron({}* * * * ? *)", "1,".repeat(30_000))).is_err());
    }
}
