//! A small regular expression engine for the syntax of JavaScript literals, without
//! backreferences and lookaround. It runs all alternatives at once (a Pike VM), so matching time
//! is linear in the text for any pattern.

use super::Error;

const MAX_PROGRAM: usize = 4_000;
const MAX_GROUPS: usize = 32;

#[derive(Debug, Clone)]
enum Set {
    Range(char, char),
    Digit(bool),
    Word(bool),
    Space(bool),
}

#[derive(Debug, Clone)]
enum Inst {
    Char(char),
    Any,
    Class(Vec<Set>, bool),
    /// Try the first target before the second.
    Split(usize, usize),
    Jump(usize),
    Save(usize),
    Start,
    End,
    Boundary(bool),
    Match,
}

#[derive(Debug)]
pub struct Regex {
    program: Vec<Inst>,
    groups: usize,
    ignore_case: bool,
    multiline: bool,
    source: String,
}

/// One match: byte offsets of the whole match and of each group.
#[derive(Debug)]
pub struct Match {
    pub start: usize,
    pub end: usize,
    pub groups: Vec<Option<(usize, usize)>>,
}

fn bad(why: &str) -> Error {
    Error::new(
        "S0303",
        format!("invalid or unsupported regular expression: {why}"),
    )
}

struct Compiler<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
    groups: usize,
    depth: usize,
}

/// A compiled fragment; jump targets are relative to its start.
type Frag = Vec<Inst>;

fn shift(f: Frag, by: usize) -> impl Iterator<Item = Inst> {
    f.into_iter().map(move |i| match i {
        Inst::Split(a, b) => Inst::Split(a + by, b + by),
        Inst::Jump(a) => Inst::Jump(a + by),
        i => i,
    })
}

fn append(to: &mut Frag, f: Frag) -> Result<(), Error> {
    let by = to.len();
    if by + f.len() > MAX_PROGRAM {
        return Err(bad("the pattern is too large"));
    }
    to.extend(shift(f, by));
    Ok(())
}

impl Compiler<'_> {
    fn alternation(&mut self) -> Result<Frag, Error> {
        let mut left = self.sequence()?;
        while self.chars.peek() == Some(&'|') {
            self.chars.next();
            let right = self.sequence()?;
            let (l, r) = (left.len(), right.len());
            if l + r + 2 > MAX_PROGRAM {
                return Err(bad("the pattern is too large"));
            }
            let mut out = vec![Inst::Split(1, l + 2)];
            out.extend(shift(left, 1));
            out.push(Inst::Jump(l + 2 + r));
            out.extend(shift(right, l + 2));
            left = out;
        }
        Ok(left)
    }

    fn sequence(&mut self) -> Result<Frag, Error> {
        let mut out = Frag::new();
        while let Some(&c) = self.chars.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.atom()?;
            let atom = self.repeat(atom)?;
            append(&mut out, atom)?;
        }
        Ok(out)
    }

    fn atom(&mut self) -> Result<Frag, Error> {
        let c = self.chars.next().ok_or_else(|| bad("unexpected end"))?;
        Ok(match c {
            '.' => vec![Inst::Any],
            '^' => vec![Inst::Start],
            '$' => vec![Inst::End],
            '[' => vec![self.class()?],
            '(' => self.group()?,
            '*' | '+' | '?' => return Err(bad("nothing to repeat")),
            '\\' => match self.chars.next().ok_or_else(|| bad("trailing \\"))? {
                'b' => vec![Inst::Boundary(true)],
                'B' => vec![Inst::Boundary(false)],
                '1'..='9' | 'k' => return Err(bad("backreferences are not supported")),
                e => match self.escape(e)? {
                    Set::Range(a, _) => vec![Inst::Char(a)],
                    set => vec![Inst::Class(vec![set], false)],
                },
            },
            c => vec![Inst::Char(c)],
        })
    }

    fn escape(&mut self, e: char) -> Result<Set, Error> {
        let one = |c| Set::Range(c, c);
        Ok(match e {
            'd' => Set::Digit(true),
            'D' => Set::Digit(false),
            'w' => Set::Word(true),
            'W' => Set::Word(false),
            's' => Set::Space(true),
            'S' => Set::Space(false),
            'n' => one('\n'),
            't' => one('\t'),
            'r' => one('\r'),
            'f' => one('\u{c}'),
            'v' => one('\u{b}'),
            '0' => one('\0'),
            'x' | 'u' => {
                let n = if e == 'x' { 2 } else { 4 };
                let hex: String = (0..n).filter_map(|_| self.chars.next()).collect();
                let c = u32::from_str_radix(&hex, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or_else(|| bad("bad hex escape"))?;
                one(c)
            }
            c => one(c),
        })
    }

    fn class(&mut self) -> Result<Inst, Error> {
        let negated = self.chars.next_if_eq(&'^').is_some();
        let mut sets = Vec::new();
        loop {
            let c = self.chars.next().ok_or_else(|| bad("unterminated ["))?;
            let set = match c {
                ']' => break,
                '\\' => match self.chars.next().ok_or_else(|| bad("trailing \\"))? {
                    'b' => Set::Range('\u{8}', '\u{8}'),
                    e => self.escape(e)?,
                },
                c => Set::Range(c, c),
            };
            if let Set::Range(a, _) = set {
                if self.chars.peek() == Some(&'-') {
                    self.chars.next();
                    match self.chars.peek() {
                        Some(']') | None => {
                            sets.push(set);
                            sets.push(Set::Range('-', '-'));
                        }
                        Some(_) => {
                            let mut b = self.chars.next().unwrap_or(a);
                            if b == '\\' {
                                let e = self.chars.next().ok_or_else(|| bad("trailing \\"))?;
                                match self.escape(e)? {
                                    Set::Range(x, _) => b = x,
                                    _ => return Err(bad("bad range")),
                                }
                            }
                            if b < a {
                                return Err(bad("range out of order"));
                            }
                            sets.push(Set::Range(a, b));
                        }
                    }
                    continue;
                }
            }
            sets.push(set);
        }
        Ok(Inst::Class(sets, negated))
    }

    fn group(&mut self) -> Result<Frag, Error> {
        self.depth += 1;
        if self.depth > 50 {
            return Err(bad("groups are nested too deeply"));
        }
        let mut capture = true;
        if self.chars.next_if_eq(&'?').is_some() {
            match self.chars.next() {
                Some(':') => capture = false,
                Some('<') if !matches!(self.chars.peek(), Some('=' | '!')) => {
                    while !matches!(self.chars.next(), Some('>') | None) {}
                }
                _ => return Err(bad("lookaround is not supported")),
            }
        }
        let n = self.groups;
        if capture {
            self.groups += 1;
            if self.groups > MAX_GROUPS {
                return Err(bad("too many groups"));
            }
        }
        let inner = self.alternation()?;
        if self.chars.next() != Some(')') {
            return Err(bad("unterminated group"));
        }
        self.depth -= 1;
        if !capture {
            return Ok(inner);
        }
        let mut out = vec![Inst::Save(2 * n + 2)];
        append(&mut out, inner)?;
        out.push(Inst::Save(2 * n + 3));
        Ok(out)
    }

    fn repeat(&mut self, atom: Frag) -> Result<Frag, Error> {
        let (min, max) = match self.chars.peek() {
            Some('*') => (0, None),
            Some('+') => (1, None),
            Some('?') => (0, Some(1)),
            Some('{') => {
                let mut ahead = self.chars.clone();
                ahead.next();
                let body: String = ahead.by_ref().take_while(|c| *c != '}').collect();
                if body.chars().count() == self.chars.clone().count() - 1 {
                    return Ok(atom);
                }
                let (a, b) = match body.split_once(',') {
                    Some((a, "")) => (a.parse::<usize>(), None),
                    Some((a, b)) => (a.parse(), Some(b.parse::<usize>().ok())),
                    None => (body.parse(), Some(body.parse().ok())),
                };
                // Braces that are not a quantifier are literal characters.
                let (Ok(a), b) = (a, b) else { return Ok(atom) };
                if b == Some(None) {
                    return Ok(atom);
                }
                let b = b.flatten();
                for _ in 0..=body.len() {
                    self.chars.next();
                }
                if a > 1000 || b.is_some_and(|b| b > 1000 || b < a) {
                    return Err(bad("repetition count out of range"));
                }
                (a, b)
            }
            _ => return Ok(atom),
        };
        self.chars.next();
        let lazy = self.chars.next_if_eq(&'?').is_some();
        let split = |a, b| {
            if lazy {
                Inst::Split(b, a)
            } else {
                Inst::Split(a, b)
            }
        };
        let n = atom.len();
        let mut out = Frag::new();
        for _ in 0..min {
            append(&mut out, atom.clone())?;
        }
        match max {
            None => {
                let at = out.len();
                out.push(split(at + 1, at + n + 2));
                append(&mut out, atom)?;
                out.push(Inst::Jump(at));
            }
            Some(max) => {
                // Each optional copy may skip to the end.
                let end = out.len() + (max - min) * (n + 1);
                if end > MAX_PROGRAM {
                    return Err(bad("the pattern is too large"));
                }
                for _ in min..max {
                    let at = out.len();
                    out.push(split(at + 1, end));
                    append(&mut out, atom.clone())?;
                }
            }
        }
        Ok(out)
    }
}

fn word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn in_set(sets: &[Set], c: char) -> bool {
    sets.iter().any(|s| match s {
        Set::Range(a, b) => (*a..=*b).contains(&c),
        Set::Digit(want) => c.is_ascii_digit() == *want,
        Set::Word(want) => word(c) == *want,
        Set::Space(want) => (c.is_whitespace() || c == '\u{feff}') == *want,
    })
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn upper(c: char) -> char {
    c.to_uppercase().next().unwrap_or(c)
}

/// One thread: where it is in the program and the positions it has saved.
type Thread = (usize, Vec<Option<usize>>);

struct Threads {
    list: Vec<Thread>,
    seen: Vec<usize>,
}

impl Regex {
    pub fn new(pattern: &str, flags: &str) -> Result<Regex, Error> {
        let mut c = Compiler {
            chars: pattern.chars().peekable(),
            groups: 0,
            depth: 0,
        };
        let body = c.alternation()?;
        if c.chars.next().is_some() {
            return Err(bad("unmatched )"));
        }
        let mut program = vec![Inst::Save(0)];
        append(&mut program, body)?;
        program.push(Inst::Save(1));
        program.push(Inst::Match);
        Ok(Regex {
            program,
            groups: c.groups,
            ignore_case: flags.contains('i'),
            multiline: flags.contains('m'),
            source: pattern.to_string(),
        })
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    /// Follows the instructions that consume nothing, keeping priority order.
    fn add(
        &self,
        t: &mut Threads,
        pc: usize,
        saved: Vec<Option<usize>>,
        text: &str,
        at: usize,
    ) -> u64 {
        let mut stack = vec![(pc, saved)];
        let mut visited = 0;
        while let Some((pc, mut saved)) = stack.pop() {
            visited += 1;
            if t.seen[pc] == at + 1 {
                continue;
            }
            t.seen[pc] = at + 1;
            let before = || text[..at].chars().next_back();
            let after = || text[at..].chars().next();
            match &self.program[pc] {
                Inst::Jump(a) => stack.push((*a, saved)),
                Inst::Split(a, b) => {
                    stack.push((*b, saved.clone()));
                    stack.push((*a, saved));
                }
                Inst::Save(n) => {
                    saved[*n] = Some(at);
                    stack.push((pc + 1, saved));
                }
                Inst::Start => {
                    if at == 0 || (self.multiline && before() == Some('\n')) {
                        stack.push((pc + 1, saved));
                    }
                }
                Inst::End => {
                    if at == text.len() || (self.multiline && after() == Some('\n')) {
                        stack.push((pc + 1, saved));
                    }
                }
                Inst::Boundary(want) => {
                    let edge = before().is_some_and(word) != after().is_some_and(word);
                    if edge == *want {
                        stack.push((pc + 1, saved));
                    }
                }
                _ => t.list.push((pc, saved)),
            }
        }
        visited
    }

    /// The leftmost match at or after byte `from`. `fuel` is charged for the work.
    pub fn find(&self, text: &str, from: usize, fuel: &mut u64) -> Result<Option<Match>, Error> {
        let slots = 2 * self.groups + 2;
        let fresh = || Threads {
            list: Vec::new(),
            seen: vec![0; self.program.len()],
        };
        let (mut now, mut next) = (fresh(), fresh());
        let mut found: Option<Vec<Option<usize>>> = None;
        let mut at = from;
        let mut work = 0;
        loop {
            if found.is_none() {
                work += self.add(&mut now, 0, vec![None; slots], text, at);
            }
            if now.list.is_empty() && found.is_some() {
                break;
            }
            let c = text[at..].chars().next();
            let width = c.map_or(1, char::len_utf8);
            *fuel = fuel
                .checked_sub(1 + std::mem::take(&mut work) + now.list.len() as u64)
                .ok_or_else(|| Error::new("U1001", "the expression took too long"))?;
            next.list.clear();
            let mut list = std::mem::take(&mut now.list);
            for (pc, saved) in list.drain(..) {
                let hit = match (&self.program[pc], c) {
                    (Inst::Match, _) => {
                        found = Some(saved);
                        // Lower priority threads cannot win any more.
                        break;
                    }
                    (Inst::Char(x), Some(c)) => {
                        *x == c || (self.ignore_case && lower(*x) == lower(c))
                    }
                    (Inst::Any, Some(c)) => !matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'),
                    (Inst::Class(sets, negated), Some(c)) => {
                        let inside = in_set(sets, c)
                            || (self.ignore_case
                                && (in_set(sets, lower(c)) || in_set(sets, upper(c))));
                        inside != *negated
                    }
                    _ => false,
                };
                if hit {
                    work += self.add(&mut next, pc + 1, saved, text, at + width);
                }
            }
            std::mem::swap(&mut now, &mut next);
            if c.is_none() {
                break;
            }
            at += width;
        }
        Ok(found.and_then(|s| {
            Some(Match {
                start: s[0]?,
                end: s[1]?,
                groups: (0..self.groups)
                    .map(|g| s[2 * g + 2].zip(s[2 * g + 3]))
                    .collect(),
            })
        }))
    }
}
