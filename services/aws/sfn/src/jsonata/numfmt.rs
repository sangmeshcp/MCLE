//! Number pictures: `$formatNumber`, `$formatBase`, `$formatInteger` and `$parseInteger`.

use super::funcs::round_half_even;
use super::value::Val;
use super::Error;

struct Symbols {
    decimal: char,
    grouping: char,
    exponent: char,
    percent: char,
    per_mille: char,
    zero: char,
    digit: char,
    separator: char,
    minus: String,
}

impl Symbols {
    fn read(options: &Val) -> Symbols {
        let get = |key: &str, default: char| match options {
            Val::Obj(o) => o
                .get(key)
                .and_then(Val::as_str)
                .and_then(|s| s.chars().next())
                .unwrap_or(default),
            _ => default,
        };
        let text = |key: &str, default: &str| match options {
            Val::Obj(o) => o
                .get(key)
                .and_then(Val::as_str)
                .map_or_else(|| default.to_string(), str::to_string),
            _ => default.to_string(),
        };
        Symbols {
            decimal: get("decimal-separator", '.'),
            grouping: get("grouping-separator", ','),
            exponent: get("exponent-separator", 'e'),
            percent: get("percent", '%'),
            per_mille: get("per-mille", '‰'),
            zero: get("zero-digit", '0'),
            digit: get("digit", '#'),
            separator: get("pattern-separator", ';'),
            minus: text("minus-sign", "-"),
        }
    }

    fn is_zero_family(&self, c: char) -> bool {
        (c as u32).wrapping_sub(self.zero as u32) < 10
    }

    fn active(&self, c: char) -> bool {
        c == self.decimal || c == self.grouping || c == self.digit || self.is_zero_family(c)
    }
}

#[derive(Default)]
struct Picture {
    prefix: String,
    suffix: String,
    scale: f64,
    min_int: usize,
    scaling: usize,
    min_frac: usize,
    max_frac: usize,
    min_exponent: usize,
    exponent: bool,
    int_groups: Vec<usize>,
    frac_groups: Vec<usize>,
    regular: Option<usize>,
}

fn fail(code: &'static str) -> Error {
    Error::new(code, "invalid number picture string")
}

fn analyse(sub: &str, s: &Symbols) -> Result<Picture, Error> {
    let chars: Vec<char> = sub.chars().collect();
    let count = |c: char| chars.iter().filter(|x| **x == c).count();
    if count(s.decimal) > 1 {
        return Err(fail("D3081"));
    }
    if count(s.percent) > 1 {
        return Err(fail("D3082"));
    }
    if count(s.per_mille) > 1 {
        return Err(fail("D3083"));
    }
    if count(s.percent) + count(s.per_mille) > 1 {
        return Err(fail("D3084"));
    }
    let Some(first) = chars.iter().position(|&c| s.active(c)) else {
        return Err(fail("D3085"));
    };
    let last = chars.iter().rposition(|&c| s.active(c)).unwrap_or(first);
    let active = &chars[first..=last];
    // An exponent separator counts only between digits.
    let exponent_at = active.iter().position(|&c| c == s.exponent);
    if active.iter().any(|&c| !s.active(c) && c != s.exponent) {
        return Err(fail("D3086"));
    }
    let (mantissa, exponent) = match exponent_at {
        Some(i) => (&active[..i], Some(&active[i + 1..])),
        None => (active, None),
    };
    if !mantissa
        .iter()
        .any(|&c| c == s.digit || s.is_zero_family(c))
    {
        return Err(fail("D3085"));
    }
    let point = mantissa.iter().position(|&c| c == s.decimal);
    let int = &mantissa[..point.unwrap_or(mantissa.len())];
    let frac = point.map_or(&[][..], |i| &mantissa[i + 1..]);
    if point.is_some_and(|i| {
        (i > 0 && mantissa[i - 1] == s.grouping) || mantissa.get(i + 1) == Some(&s.grouping)
    }) {
        return Err(fail("D3087"));
    }
    if point.is_none() && int.last() == Some(&s.grouping) {
        return Err(fail("D3088"));
    }
    if mantissa
        .windows(2)
        .any(|w| w[0] == s.grouping && w[1] == s.grouping)
    {
        return Err(fail("D3089"));
    }
    let first_zero = int.iter().position(|&c| s.is_zero_family(c));
    if first_zero.is_some_and(|i| int[i..].contains(&s.digit)) {
        return Err(fail("D3090"));
    }
    let first_hash = frac.iter().position(|&c| c == s.digit);
    if first_hash.is_some_and(|i| frac[i..].iter().any(|&c| s.is_zero_family(c))) {
        return Err(fail("D3091"));
    }
    let percent = sub.contains(s.percent);
    let mille = sub.contains(s.per_mille);
    let mut min_exponent = 0;
    if let Some(e) = exponent {
        if percent || mille {
            return Err(fail("D3092"));
        }
        if e.is_empty() || !e.iter().all(|&c| s.is_zero_family(c)) {
            return Err(fail("D3093"));
        }
        min_exponent = e.len();
    }
    let digit = |c: &&char| **c == s.digit || s.is_zero_family(**c);
    let zeros = |p: &[char]| p.iter().filter(|&&c| s.is_zero_family(c)).count();
    let int_groups: Vec<usize> = int
        .iter()
        .enumerate()
        .filter(|(_, &c)| c == s.grouping)
        .map(|(i, _)| int[i..].iter().filter(digit).count())
        .collect();
    let frac_groups = frac
        .iter()
        .enumerate()
        .filter(|(_, &c)| c == s.grouping)
        .map(|(i, _)| frac[..i].iter().filter(digit).count())
        .collect();
    fn gcd(a: usize, b: usize) -> usize {
        if b == 0 {
            a
        } else {
            gcd(b, a % b)
        }
    }
    let step = int_groups.iter().copied().fold(0, gcd);
    let digits = int.iter().filter(digit).count();
    let regular = (step > 0
        && (1..=digits.saturating_sub(1) / step).all(|k| int_groups.contains(&(k * step))))
    .then_some(step);
    let mut p = Picture {
        prefix: chars[..first].iter().collect(),
        suffix: chars[last + 1..].iter().collect(),
        scale: if percent {
            100.0
        } else if mille {
            1000.0
        } else {
            1.0
        },
        min_int: zeros(int),
        scaling: zeros(int),
        min_frac: zeros(frac),
        max_frac: frac.iter().filter(digit).count(),
        min_exponent,
        exponent: exponent.is_some(),
        int_groups,
        frac_groups,
        regular,
    };
    if p.min_int == 0 && p.max_frac == 0 {
        if p.exponent {
            p.min_frac = 1;
            p.max_frac = 1;
        } else {
            p.min_int = 1;
        }
    }
    if p.exponent && p.min_int == 0 && int.contains(&s.digit) {
        p.min_int = 1;
    }
    if p.min_int == 0 && p.min_frac == 0 {
        p.min_frac = 1;
    }
    p.max_frac = p.max_frac.max(p.min_frac);
    if p.max_frac > 300 || p.min_int > 300 {
        return Err(fail("D3080"));
    }
    Ok(p)
}

pub fn decimal(n: f64, picture: &str, options: &Val) -> Result<String, Error> {
    let s = Symbols::read(options);
    if picture.chars().count() > 200 {
        return Err(fail("D3080"));
    }
    let subs: Vec<&str> = picture.split(s.separator).collect();
    if subs.len() > 2 {
        return Err(fail("D3080"));
    }
    let positive = analyse(subs[0], &s)?;
    let negative = subs.get(1).map(|sub| analyse(sub, &s)).transpose()?;
    let minus = n < 0.0;
    let (p, prefix) = match (&negative, minus) {
        (Some(neg), true) => (neg, neg.prefix.clone()),
        (None, true) => (&positive, format!("{}{}", s.minus, positive.prefix)),
        _ => (&positive, positive.prefix.clone()),
    };
    let mut value = n.abs() * p.scale;
    let mut exponent = 0i32;
    if p.exponent && value != 0.0 {
        let high = 10f64.powi(p.scaling as i32);
        let low = 10f64.powi(p.scaling as i32 - 1);
        while value >= high && exponent < 400 {
            value /= 10.0;
            exponent += 1;
        }
        while value < low && exponent > -400 {
            value *= 10.0;
            exponent -= 1;
        }
    }
    let rounded = round_half_even(value, p.max_frac as i32);
    let text = format!("{rounded:.*}", p.max_frac);
    let (int, frac) = text.split_once('.').unwrap_or((&text, ""));
    let mut int = int.trim_start_matches('0').to_string();
    while int.len() < p.min_int {
        int.insert(0, '0');
    }
    let mut frac = frac.trim_end_matches('0').to_string();
    while frac.len() < p.min_frac {
        frac.push('0');
    }
    let digit = |c: char| char::from_u32(s.zero as u32 + (c as u32 - '0' as u32)).unwrap_or(c);
    let mut out = prefix;
    let len = int.len();
    for (i, c) in int.chars().enumerate() {
        out.push(digit(c));
        let left = len - i - 1;
        let grouped = match p.regular {
            Some(g) => left % g == 0,
            None => p.int_groups.contains(&left),
        };
        if left > 0 && grouped {
            out.push(s.grouping);
        }
    }
    if !frac.is_empty() {
        out.push(s.decimal);
        for (i, c) in frac.chars().enumerate() {
            if i > 0 && p.frac_groups.contains(&i) {
                out.push(s.grouping);
            }
            out.push(digit(c));
        }
    }
    if p.exponent {
        out.push(s.exponent);
        if exponent < 0 {
            out.push_str(&s.minus);
        }
        let e = format!(
            "{:0width$}",
            exponent.unsigned_abs(),
            width = p.min_exponent
        );
        out.extend(e.chars().map(digit));
    }
    out.push_str(&p.suffix);
    Ok(out)
}

pub fn base(n: f64, radix: f64) -> Result<String, Error> {
    let radix = radix.round_ties_even();
    if !(2.0..=36.0).contains(&radix) {
        return Err(Error::new("D3100", "the radix must be between 2 and 36"));
    }
    let mut v = n.round_ties_even().abs();
    if v > 9.0e15 {
        return Err(Error::new("D1001", "number out of range"));
    }
    let radix = radix as u64;
    let mut int = v as u64;
    let mut digits = Vec::new();
    loop {
        let d = (int % radix) as u32;
        digits.push(char::from_digit(d, radix as u32).unwrap_or('0'));
        int /= radix;
        if int == 0 {
            break;
        }
    }
    v = n.round_ties_even();
    if v < 0.0 {
        digits.push('-');
    }
    Ok(digits.iter().rev().collect())
}

const UNITS: [&str; 20] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
];
const ORDINALS: [&str; 20] = [
    "zeroth",
    "first",
    "second",
    "third",
    "fourth",
    "fifth",
    "sixth",
    "seventh",
    "eighth",
    "ninth",
    "tenth",
    "eleventh",
    "twelfth",
    "thirteenth",
    "fourteenth",
    "fifteenth",
    "sixteenth",
    "seventeenth",
    "eighteenth",
    "nineteenth",
];
const TENS: [&str; 8] = [
    "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
];
const SCALES: [&str; 4] = ["thousand", "million", "billion", "trillion"];

fn words(n: f64, ordinal: bool) -> String {
    if n < 20.0 {
        let table = if ordinal { &ORDINALS } else { &UNITS };
        return table[n as usize].to_string();
    }
    if n < 100.0 {
        let n = n as usize;
        let tens = TENS[n / 10 - 2];
        return match n % 10 {
            0 if ordinal => format!("{}ieth", &tens[..tens.len() - 1]),
            0 => tens.to_string(),
            r => format!("{tens}-{}", words(r as f64, ordinal)),
        };
    }
    let suffix = if ordinal { "th" } else { "" };
    if n < 1000.0 {
        let head = format!("{} hundred", UNITS[(n / 100.0) as usize]);
        let rest = n % 100.0;
        return if rest == 0.0 {
            format!("{head}{suffix}")
        } else {
            format!("{head} and {}", words(rest, ordinal))
        };
    }
    let magnitude = SCALES
        .iter()
        .enumerate()
        .rev()
        .find(|(i, _)| n >= 1000f64.powi(*i as i32 + 1))
        .map_or(0, |m| m.0);
    let factor = 1000f64.powi(magnitude as i32 + 1);
    let head = format!(
        "{} {}",
        words((n / factor).floor(), false),
        SCALES[magnitude]
    );
    let rest = n % factor;
    if rest == 0.0 {
        format!("{head}{suffix}")
    } else {
        let joint = if rest < 100.0 { " and " } else { ", " };
        format!("{head}{joint}{}", words(rest, ordinal))
    }
}

fn parse_words(text: &str) -> Option<f64> {
    let mut stack: Vec<f64> = Vec::new();
    let text = text.to_lowercase();
    for word in text
        .split([' ', ',', '-'])
        .filter(|w| !w.is_empty() && *w != "and")
    {
        let plain = word.strip_suffix("th").unwrap_or(word);
        let value = UNITS
            .iter()
            .position(|w| *w == word)
            .or_else(|| ORDINALS.iter().position(|w| *w == word))
            .map(|i| i as f64)
            .or_else(|| {
                TENS.iter().enumerate().find_map(|(i, w)| {
                    (*w == word || format!("{}ieth", &w[..w.len() - 1]) == word)
                        .then_some((i + 2) as f64 * 10.0)
                })
            });
        match value {
            Some(v) => stack.push(v),
            None => {
                let factor = if plain == "hundred" {
                    100.0
                } else {
                    1000f64.powi(SCALES.iter().position(|s| *s == plain)? as i32 + 1)
                };
                let mut sum = 0.0;
                while stack.last().is_some_and(|v| *v < factor) {
                    sum += stack.pop()?;
                }
                // "trillion trillion" multiplies twice.
                if sum == 0.0 {
                    sum = stack.pop()?;
                }
                stack.push(sum * factor);
            }
        }
    }
    (!stack.is_empty()).then(|| stack.iter().sum())
}

const ROMAN: [(u64, &str); 13] = [
    (1000, "m"),
    (900, "cm"),
    (500, "d"),
    (400, "cd"),
    (100, "c"),
    (90, "xc"),
    (50, "l"),
    (40, "xl"),
    (10, "x"),
    (9, "ix"),
    (5, "v"),
    (4, "iv"),
    (1, "i"),
];

fn roman(mut n: u64) -> String {
    let mut out = String::new();
    for (v, s) in ROMAN {
        while n >= v {
            out.push_str(s);
            n -= v;
        }
    }
    out
}

fn letters(mut n: u64) -> String {
    let mut out = Vec::new();
    while n > 0 {
        n -= 1;
        out.push(char::from(b'a' + (n % 26) as u8));
        n /= 26;
    }
    out.iter().rev().collect()
}

/// The zero of the decimal digit family `c` belongs to.
fn family(c: char) -> Option<u32> {
    [0x30, 0x660, 0x6f0, 0x966, 0x9e6, 0xe50, 0xff10, 0x1d7ce]
        .into_iter()
        .find(|zero| (c as u32).wrapping_sub(*zero) < 10)
}

fn ordinal_suffix(n: f64) -> &'static str {
    let n = (n.abs() % 100.0) as u64;
    match (n % 10, n) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    }
}

fn split_modifier(picture: &str) -> (&str, bool) {
    match picture.rsplit_once(';') {
        Some((primary, modifier)) => (primary, modifier.starts_with('o')),
        None => (picture, false),
    }
}

/// `$formatInteger`.
pub fn integer(n: f64, picture: &str) -> Result<String, Error> {
    let (primary, ordinal) = split_modifier(picture);
    let negative = n < 0.0;
    let n = n.abs().floor();
    if n > 1e60 {
        return Err(Error::new("D1001", "number out of range"));
    }
    let sign = |s: String| if negative { format!("-{s}") } else { s };
    let small = || {
        (n < 1e6)
            .then_some(n as u64)
            .ok_or_else(|| Error::new("D1001", "number out of range for this format"))
    };
    Ok(sign(match primary {
        "w" => words(n, ordinal),
        "W" => words(n, ordinal).to_uppercase(),
        "Ww" => words(n, ordinal)
            .split(' ')
            .map(|w| {
                if w == "and" {
                    return w.to_string();
                }
                w.split('-').map(capitalise).collect::<Vec<_>>().join("-")
            })
            .collect::<Vec<_>>()
            .join(" "),
        "i" => roman(small()?),
        "I" => roman(small()?).to_uppercase(),
        "a" => letters(small()?),
        "A" => letters(small()?).to_uppercase(),
        _ => {
            let chars: Vec<char> = primary.chars().collect();
            let mut zero = None;
            let mut mandatory = 0;
            let mut groups: Vec<(usize, char)> = Vec::new();
            let mut digits_to_right = 0;
            for &c in chars.iter().rev() {
                if let Some(z) = family(c) {
                    if zero.replace(z).is_some_and(|was| was != z) {
                        return Err(Error::new("D3131", "mixed digit families"));
                    }
                    mandatory += 1;
                    digits_to_right += 1;
                } else if c == '#' {
                    digits_to_right += 1;
                } else {
                    groups.push((digits_to_right, c));
                }
            }
            let Some(zero) = zero.filter(|_| mandatory <= 100) else {
                return Err(Error::new("D3130", "unsupported number format"));
            };
            let step = groups.first().map_or(0, |g| g.0);
            let regular = step > 0
                && groups
                    .iter()
                    .enumerate()
                    .all(|(i, g)| g.0 == step * (i + 1) && g.1 == groups[0].1)
                // A wider gap above the last separator means the pattern is irregular.
                && digits_to_right - groups.last().map_or(0, |g| g.0) <= step;
            let mut digits = format!("{n:.0}");
            while digits.len() < mandatory {
                digits.insert(0, '0');
            }
            let len = digits.len();
            let mut out = String::new();
            for (i, d) in digits.chars().enumerate() {
                out.push(char::from_u32(zero + d as u32 - '0' as u32).unwrap_or(d));
                let left = len - i - 1;
                if left == 0 {
                    continue;
                }
                let separator = if regular {
                    (left % step == 0).then(|| groups[0].1)
                } else {
                    groups.iter().find(|g| g.0 == left).map(|g| g.1)
                };
                out.extend(separator);
            }
            if ordinal {
                out.push_str(ordinal_suffix(n));
            }
            out
        }
    }))
}

pub fn capitalise(w: &str) -> String {
    let mut c = w.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// `$parseInteger`; `None` if the text does not fit the picture.
pub fn parse_integer(text: &str, picture: &str) -> Result<Option<f64>, Error> {
    let (primary, ordinal) = split_modifier(picture);
    Ok(match primary {
        "w" | "W" | "Ww" => parse_words(text),
        "i" | "I" => {
            let mut rest = text.to_lowercase();
            let mut n = 0;
            for (v, s) in ROMAN {
                while let Some(r) = rest.strip_prefix(s) {
                    rest = r.to_string();
                    n += v;
                    if n > 1_000_000 {
                        return Ok(None);
                    }
                }
            }
            (rest.is_empty()).then_some(n as f64)
        }
        "a" | "A" => text
            .to_lowercase()
            .chars()
            .try_fold(0f64, |n, c| {
                c.is_ascii_lowercase()
                    .then(|| n * 26.0 + f64::from(c as u32 - 'a' as u32 + 1))
            })
            .filter(|n| n.is_finite()),
        _ => {
            if !primary.chars().any(|c| family(c).is_some()) {
                return Err(Error::new("D3130", "unsupported number format"));
            }
            let mut body = text;
            if ordinal {
                body = body.trim_end_matches(char::is_alphabetic);
            }
            let negative = body.starts_with('-');
            let digits: String = body
                .chars()
                .filter_map(|c| family(c).and_then(|z| char::from_digit(c as u32 - z, 10)))
                .collect();
            digits
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .map(|n| if negative { -n } else { n })
        }
    })
}
