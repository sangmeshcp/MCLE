//! `$now`, `$fromMillis` and `$toMillis`, with XPath date and time picture strings.

use super::numfmt;
use super::Error;
use time::{Date, Month, OffsetDateTime};

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];
const ISO: &str = "[Y0001]-[M01]-[D01]T[H01]:[m01]:[s01].[f001][Z01:01t]";

#[derive(Debug)]
struct Marker {
    component: char,
    format: String,
    ordinal: bool,
    /// `Z` for UTC.
    traditional: bool,
    min: Option<usize>,
    max: Option<usize>,
}

enum Part {
    Text(String),
    Field(Marker),
}

fn parse_picture(picture: &str) -> Result<Vec<Part>, Error> {
    if picture.len() > 1000 {
        return Err(Error::new("D3135", "the picture string is too long"));
    }
    let mut parts = Vec::new();
    let mut text = String::new();
    let mut chars = picture.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '[' if chars.next_if_eq(&'[').is_some() => text.push('['),
            ']' if chars.next_if_eq(&']').is_some() => text.push(']'),
            '[' => {
                if !text.is_empty() {
                    parts.push(Part::Text(std::mem::take(&mut text)));
                }
                let mut body = String::new();
                loop {
                    match chars.next() {
                        Some(']') => break,
                        Some(c) if c.is_whitespace() => {}
                        Some(c) => body.push(c),
                        None => return Err(Error::new("D3135", "a [ has no closing ]")),
                    }
                }
                parts.push(Part::Field(marker(&body)?));
            }
            c => text.push(c),
        }
    }
    if !text.is_empty() {
        parts.push(Part::Text(text));
    }
    Ok(parts)
}

fn marker(body: &str) -> Result<Marker, Error> {
    let mut chars = body.chars();
    let component = chars.next().unwrap_or(' ');
    if !"YMDdFWwXxHhPmsfZzCE".contains(component) {
        return Err(Error::new(
            "D3132",
            format!("unknown component specifier {component}"),
        ));
    }
    let mut rest: String = chars.collect();
    let (mut min, mut max) = (None, None);
    if let Some(comma) = rest.rfind(',') {
        let width = rest.split_off(comma);
        let width = &width[1..];
        let (a, b) = width.split_once('-').unwrap_or((width, ""));
        let number = |s: &str| s.parse::<usize>().ok().map(|n| n.min(100));
        (min, max) = (number(a), number(b));
    }
    let mut ordinal = false;
    let mut traditional = false;
    if rest.len() > 1 {
        match rest.pop() {
            Some('o') => ordinal = true,
            Some('t') => traditional = true,
            Some('c') => {}
            Some(c) => rest.push(c),
            None => {}
        }
    }
    if rest.is_empty() {
        rest = match component {
            'F' | 'P' | 'C' | 'E' => "n",
            'm' | 's' => "01",
            'Z' | 'z' => "01:01",
            _ => "1",
        }
        .into();
    }
    Ok(Marker {
        component,
        format: rest,
        ordinal,
        traditional,
        min,
        max,
    })
}

impl Marker {
    fn named(&self) -> bool {
        matches!(self.format.as_str(), "N" | "n" | "Nn")
    }

    fn mandatory_digits(&self) -> usize {
        self.format.chars().filter(|c| c.is_numeric()).count()
    }

    fn name(&self, name: &str) -> String {
        let mut out = match self.format.as_str() {
            "N" => name.to_uppercase(),
            "n" => name.to_lowercase(),
            _ => name.to_string(),
        };
        if let Some(max) = self.max {
            out = out.chars().take(max).collect();
        }
        while out.chars().count() < self.min.unwrap_or(0) {
            out.push(' ');
        }
        out
    }
}

/// `+hhmm` or `-hhmm` as minutes.
fn offset_minutes(tz: Option<&str>) -> Result<i64, Error> {
    let Some(tz) = tz.filter(|t| !t.is_empty()) else {
        return Ok(0);
    };
    let n: i64 = tz
        .parse()
        .ok()
        .filter(|n: &i64| n.unsigned_abs() <= 2400)
        .ok_or_else(|| Error::new("D3134", "the timezone must look like +0100"))?;
    Ok(n / 100 * 60 + n % 100)
}

fn thursday_of(date: Date) -> Date {
    let back = i64::from(date.weekday().number_days_from_monday());
    date.checked_add(time::Duration::days(3 - back))
        .unwrap_or(date)
}

fn zone(m: &Marker, offset: i64) -> Result<String, Error> {
    let sign = if offset < 0 { '-' } else { '+' };
    let (h, min) = (offset.abs() / 60, offset.abs() % 60);
    let digits = m.mandatory_digits();
    let body = if m.format.contains(|c: char| !c.is_numeric()) {
        format!("{sign}{h:02}:{min:02}")
    } else {
        match digits {
            1 | 2 if min == 0 => format!("{sign}{h:0digits$}"),
            1 | 2 => format!("{sign}{h:0digits$}:{min:02}"),
            3 | 4 => format!("{sign}{h:0width$}{min:02}", width = digits - 2),
            _ => return Err(Error::new("D3134", "a timezone has at most 4 digits")),
        }
    };
    Ok(match (m.component, m.traditional && offset == 0) {
        ('z', _) => format!("GMT{body}"),
        (_, true) => "Z".into(),
        _ => body,
    })
}

pub fn format(ms: i64, picture: Option<&str>, tz: Option<&str>) -> Result<String, Error> {
    let offset = offset_minutes(tz)?;
    let range = || Error::new("D3137", "the time is out of range");
    let local = ms.checked_add(offset * 60_000).ok_or_else(range)?;
    let t = OffsetDateTime::from_unix_timestamp_nanos(i128::from(local) * 1_000_000)
        .map_err(|_| range())?;
    let date = t.date();
    let parts = parse_picture(picture.unwrap_or(ISO))?;
    let mut out = String::new();
    for part in parts {
        let m = match part {
            Part::Text(s) => {
                out.push_str(&s);
                continue;
            }
            Part::Field(m) => m,
        };
        if out.len() > 100_000 {
            return Err(range());
        }
        let value: i64 = match m.component {
            'Y' => i64::from(date.year()),
            'X' => i64::from(thursday_of(date).year()),
            'M' => i64::from(u8::from(date.month())),
            'x' => i64::from(u8::from(thursday_of(date).month())),
            'D' => i64::from(date.day()),
            'd' => i64::from(date.ordinal()),
            'F' => i64::from(date.weekday().number_from_monday()),
            'W' => i64::from((thursday_of(date).ordinal() - 1) / 7 + 1),
            'w' => i64::from((thursday_of(date).day() - 1) / 7 + 1),
            'H' => i64::from(t.hour()),
            'h' => i64::from((t.hour() + 11) % 12 + 1),
            'm' => i64::from(t.minute()),
            's' => i64::from(t.second()),
            'f' => i64::from(t.millisecond()),
            'P' => {
                let half = if t.hour() < 12 { "am" } else { "pm" };
                out.push_str(&match m.format.as_str() {
                    "N" => half.to_uppercase(),
                    _ => half.to_string(),
                });
                continue;
            }
            'C' | 'E' => {
                out.push_str("ISO");
                continue;
            }
            _ => {
                out.push_str(&zone(&m, offset)?);
                continue;
            }
        };
        if m.named() {
            let name = match m.component {
                'M' | 'x' => MONTHS[(value - 1) as usize],
                'F' => DAYS[(value - 1) as usize],
                _ => return Err(Error::new("D3133", "this component has no name form")),
            };
            out.push_str(&m.name(name));
            continue;
        }
        let digits = m.mandatory_digits();
        let mut value = value;
        if m.component == 'f' {
            let want = digits.max(m.min.unwrap_or(0));
            let mut s = format!("{value:03}");
            if want >= 3 {
                s.push_str(&"0".repeat(want - 3));
            } else if want > 1 {
                s.truncate(want);
            } else {
                s = value.to_string();
            }
            out.push_str(&s);
            continue;
        }
        // A width on the year keeps only its last digits.
        if matches!(m.component, 'Y' | 'X') {
            let written = (digits >= 2 && !m.format.contains(',')).then_some(digits);
            let keep = m.max.or(written).or(m.min);
            if let Some(keep) = keep.filter(|k| *k < 18) {
                value %= 10i64.pow(keep as u32);
            }
        }
        let mut format = m.format.clone();
        if matches!(m.component, 'Y' | 'X') {
            // No more leading zeros than the width keeps.
            if let Some(max) = m.max.filter(|max| *max < digits) {
                format = "0".repeat(max.max(1));
            }
        }
        if m.ordinal {
            format.push_str(";o");
        }
        let mut s = numfmt::integer(value as f64, &format)?;
        if digits > 0 {
            while s.chars().count() < m.min.unwrap_or(0) {
                s.insert(0, '0');
            }
        }
        out.push_str(&s);
    }
    Ok(out)
}

#[derive(Default)]
struct Fields {
    year: Option<i64>,
    month: Option<i64>,
    day: Option<i64>,
    day_of_year: Option<i64>,
    hour: Option<i64>,
    half_hour: Option<i64>,
    pm: Option<bool>,
    minute: Option<i64>,
    second: Option<i64>,
    milli: Option<i64>,
    offset: i64,
}

fn epoch(year: i64, month: i64, day: i64) -> Option<i64> {
    let date = Date::from_calendar_date(
        i32::try_from(year).ok()?,
        Month::try_from(u8::try_from(month).ok()?).ok()?,
        u8::try_from(day).ok()?,
    )
    .ok()?;
    Some(date.midnight().assume_utc().unix_timestamp() * 1000)
}

/// The ISO 8601 forms `$toMillis` reads without a picture.
fn parse_iso(s: &str) -> Option<i64> {
    let digits = |s: &str, n: usize| -> Option<(i64, String)> {
        let head = s.get(..n)?;
        head.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| Some((head.parse().ok()?, s[n..].to_string())))?
    };
    let (year, mut rest) = digits(s, 4)?;
    let (mut month, mut day) = (1, 1);
    if let Some(r) = rest.strip_prefix('-') {
        (month, rest) = digits(r, 2)?;
        if let Some(r) = rest.strip_prefix('-') {
            (day, rest) = digits(r, 2)?;
        }
    }
    let mut ms = epoch(year, month, day)?;
    if let Some(r) = rest.strip_prefix('T') {
        let (hour, r) = digits(r, 2)?;
        let (minute, mut r) = digits(r.strip_prefix(':')?, 2)?;
        let mut second = 0;
        if let Some(x) = r.strip_prefix(':') {
            (second, r) = digits(x, 2)?;
        }
        let mut milli = 0;
        if let Some(x) = r.strip_prefix('.') {
            let n = x.find(|c: char| !c.is_ascii_digit()).unwrap_or(x.len());
            if n == 0 {
                return None;
            }
            milli = format!("{:0<3}", &x[..n.min(3)]).parse().ok()?;
            r = x[n..].to_string();
        }
        if hour > 24 || minute > 59 || second > 60 {
            return None;
        }
        ms += ((hour * 60 + minute) * 60 + second) * 1000 + milli;
        rest = r;
        if rest == "Z" {
            rest.clear();
        } else if rest.starts_with(['+', '-']) {
            let sign = if rest.starts_with('-') { -1 } else { 1 };
            let (h, r) = digits(&rest[1..], 2)?;
            let (m, r) = digits(r.strip_prefix(':').unwrap_or(&r), 2)?;
            ms -= sign * (h * 60 + m) * 60_000;
            rest = r;
        }
    }
    rest.is_empty().then_some(ms)
}

/// Reads one field from the front of `s`; `fixed` limits the digits when fields touch.
fn read_field<'a>(m: &Marker, s: &'a str, fixed: Option<usize>, f: &mut Fields) -> Option<&'a str> {
    let c = m.component;
    if matches!(c, 'Z' | 'z') {
        let mut s = if c == 'z' { s.strip_prefix("GMT")? } else { s };
        if let Some(r) = s.strip_prefix('Z') {
            return Some(r);
        }
        let sign = match s.chars().next()? {
            '+' => 1,
            '-' => -1,
            _ => return None,
        };
        s = &s[1..];
        let n = s
            .find(|c: char| !c.is_ascii_digit() && c != ':')
            .unwrap_or(s.len());
        let (body, rest) = s.split_at(n);
        let (h, min) = match body.split_once(':') {
            Some((h, m)) => (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?),
            None if body.len() > 2 => {
                let n: i64 = body.parse().ok()?;
                (n / 100, n % 100)
            }
            None => (body.parse().ok()?, 0),
        };
        if h > 24 || min > 59 {
            return None;
        }
        f.offset = sign * (h * 60 + min);
        return Some(rest);
    }
    if c == 'P' {
        let head = s.get(..2)?.to_lowercase();
        f.pm = Some(match head.as_str() {
            "am" => false,
            "pm" => true,
            _ => return None,
        });
        return Some(&s[2..]);
    }
    let (value, rest) = if m.named() {
        let names: &[&str] = match c {
            'M' | 'x' => &MONTHS,
            'F' => &DAYS,
            _ => return None,
        };
        let found = names.iter().enumerate().find_map(|(i, name)| {
            let want = m.max.map_or(name.len(), |x| x.min(name.len()));
            let head = s.get(..want)?;
            head.eq_ignore_ascii_case(&name[..want])
                .then_some((i as i64 + 1, &s[want..]))
        })?;
        found
    } else if m.mandatory_digits() > 0 {
        let limit = fixed.unwrap_or(usize::MAX);
        let mut end = s.bytes().take(limit).take_while(u8::is_ascii_digit).count();
        let value: i64 = s[..end].parse().ok()?;
        if c == 'f' {
            let value = format!("{:0<3}", &s[..end.min(3)]).parse().ok()?;
            f.milli = Some(value);
            return Some(&s[end..]);
        }
        if m.ordinal {
            let suffix = s.get(end..end + 2)?;
            if !["st", "nd", "rd", "th"].contains(&suffix) {
                return None;
            }
            end += 2;
        }
        (value, &s[end..])
    } else {
        // Words, roman numerals and letters run while they still read as a number.
        let mut ends: Vec<usize> = s.char_indices().map(|(i, c)| i + c.len_utf8()).collect();
        ends.truncate(100);
        let allowed = |c: char| match m.format.as_str() {
            "i" | "I" => "ivxlcdmIVXLCDM".contains(c),
            _ => c.is_alphabetic() || matches!(c, ' ' | '-' | ','),
        };
        ends.retain(|&e| s[..e].chars().all(allowed));
        let (end, value) = ends.iter().rev().find_map(|&e| {
            let head = &s[..e];
            if head.ends_with([' ', '-', ',']) {
                return None;
            }
            Some((e, numfmt::parse_integer(head, &m.format).ok()??))
        })?;
        (value as i64, &s[end..])
    };
    match c {
        'Y' => f.year = Some(value),
        'M' => f.month = Some(value),
        'D' => f.day = Some(value),
        'd' => f.day_of_year = Some(value),
        'H' => f.hour = Some(value),
        'h' => f.half_hour = Some(value),
        'm' => f.minute = Some(value),
        's' => f.second = Some(value),
        _ => {}
    }
    Some(rest)
}

fn compose(f: &Fields, now_ms: i64) -> Result<Option<i64>, Error> {
    let gap = || Error::new("D3136", "the date and time are not fully specified");
    let now = OffsetDateTime::from_unix_timestamp_nanos(i128::from(now_ms) * 1_000_000)
        .unwrap_or(OffsetDateTime::UNIX_EPOCH);
    let by_day = f.day_of_year.is_some();
    let date_given = [
        f.year.is_some(),
        by_day || f.month.is_some(),
        by_day || f.day.is_some(),
    ];
    let time_given = [
        f.hour.is_some() || f.half_hour.is_some(),
        f.minute.is_some(),
        f.second.is_some(),
        f.milli.is_some(),
    ];
    let given: Vec<bool> = date_given.iter().chain(&time_given).copied().collect();
    let Some(first) = given.iter().position(|g| *g) else {
        return Ok(None);
    };
    let last = given.iter().rposition(|g| *g).unwrap_or(first);
    // Fields before the first one given come from now; none may be missing in between.
    if given[first..=last].contains(&false) {
        return Err(gap());
    }
    let year = f.year.unwrap_or(i64::from(now.year()));
    let midnight = if let Some(d) = f.day_of_year {
        let start = epoch(year, 1, 1);
        start
            .filter(|_| (0..=366).contains(&d))
            .map(|s| s + (d - 1) * 86_400_000)
    } else {
        let month = f.month.unwrap_or(if first > 1 {
            i64::from(u8::from(now.month()))
        } else {
            1
        });
        let day = f
            .day
            .unwrap_or(if first > 2 { i64::from(now.day()) } else { 1 });
        epoch(year, month, day)
    };
    let Some(midnight) = midnight else {
        return Ok(None);
    };
    let hour = f
        .hour
        .or_else(|| {
            f.half_hour
                .map(|h| h % 12 + if f.pm == Some(true) { 12 } else { 0 })
        })
        .unwrap_or(0);
    let minute = f.minute.unwrap_or(0);
    let second = f.second.unwrap_or(0);
    if !(0..=24).contains(&hour) || !(0..60).contains(&minute) || !(0..=60).contains(&second) {
        return Ok(None);
    }
    Ok(Some(
        midnight + ((hour * 60 + minute - f.offset) * 60 + second) * 1000 + f.milli.unwrap_or(0),
    ))
}

/// `$toMillis`; `None` if the text does not fit the picture.
pub fn parse(s: &str, picture: Option<&str>, now_ms: i64) -> Result<Option<i64>, Error> {
    if s.len() > 1000 {
        return Ok(None);
    }
    let Some(picture) = picture else {
        return parse_iso(s)
            .map(Some)
            .ok_or_else(|| Error::new("D3110", format!("{s:?} is not an ISO 8601 timestamp")));
    };
    let parts = parse_picture(picture)?;
    let mut fields = Fields::default();
    let mut rest = s;
    for (i, part) in parts.iter().enumerate() {
        match part {
            Part::Text(t) => {
                let Some(r) = rest.get(..t.len()).filter(|h| h.eq_ignore_ascii_case(t)) else {
                    return Ok(None);
                };
                rest = &rest[r.len()..];
            }
            Part::Field(m) => {
                let touching = matches!(parts.get(i + 1), Some(Part::Field(n))
                    if n.mandatory_digits() > 0 && !matches!(n.component, 'Z' | 'z'));
                let width = m.mandatory_digits().max(m.min.unwrap_or(0));
                let fixed = touching.then(|| m.max.unwrap_or(width));
                if matches!(m.component, 'X' | 'x' | 'W' | 'w') {
                    return Err(Error::new("D3136", "week numbers cannot be read"));
                }
                if m.named() && !matches!(m.component, 'M' | 'x' | 'F' | 'P') {
                    return Err(Error::new("D3133", "this component has no name form"));
                }
                let Some(r) = read_field(m, rest, fixed, &mut fields) else {
                    return Ok(None);
                };
                rest = r;
            }
        }
    }
    if !rest.is_empty() {
        return Ok(None);
    }
    compose(&fields, now_ms)
}
