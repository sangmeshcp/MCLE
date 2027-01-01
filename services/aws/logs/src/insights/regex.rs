//! A small backtracking matcher for the regular expressions of `like`, `=~` and `parse`:
//! literals, `.`, classes, anchors, groups (also named), alternation, greedy and lazy
//! quantifiers and the `(?i)` flag. Other constructs are refused.

use std::cell::Cell;

/// Steps one match attempt may take, so a pathological pattern cannot hang a query.
const BUDGET: usize = 200_000;
const MAX_DEPTH: usize = 2_000;

#[derive(Debug)]
enum Node {
    Char(char),
    Any,
    Class(bool, Vec<(char, char)>),
    Start,
    End,
    WordBoundary(bool),
    Group(Option<usize>, Vec<Vec<Node>>),
    Repeat(Box<Node>, usize, usize, bool),
}

#[derive(Debug)]
pub struct Regex {
    alternatives: Vec<Vec<Node>>,
    insensitive: bool,
    /// The names of the named groups, by group number.
    pub names: Vec<String>,
}

type Spans = Vec<Option<(usize, usize)>>;

struct Parser<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
    names: Vec<String>,
    depth: usize,
}

fn class_escape(c: char) -> Option<(bool, Vec<(char, char)>)> {
    let word = || vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')];
    let space = || vec![(' ', ' '), ('\t', '\r')];
    Some(match c {
        'd' => (false, vec![('0', '9')]),
        'D' => (true, vec![('0', '9')]),
        'w' => (false, word()),
        'W' => (true, word()),
        's' => (false, space()),
        'S' => (true, space()),
        _ => return None,
    })
}

fn literal_escape(c: char) -> Result<char, String> {
    Ok(match c {
        'n' => '\n',
        't' => '\t',
        'r' => '\r',
        c if !c.is_ascii_alphanumeric() => c,
        c => return Err(format!("unsupported escape \\{c}")),
    })
}

impl Parser<'_> {
    fn alternatives(&mut self) -> Result<Vec<Vec<Node>>, String> {
        let mut all = vec![self.sequence()?];
        while self.chars.next_if_eq(&'|').is_some() {
            all.push(self.sequence()?);
        }
        Ok(all)
    }

    fn sequence(&mut self) -> Result<Vec<Node>, String> {
        let mut out = Vec::new();
        while let Some(&c) = self.chars.peek() {
            if c == '|' || c == ')' {
                break;
            }
            self.chars.next();
            let atom = match c {
                '.' => Node::Any,
                '^' => Node::Start,
                '$' => Node::End,
                '[' => self.class()?,
                '(' => self.group()?,
                '\\' => {
                    let e = self.chars.next().ok_or("trailing backslash")?;
                    match class_escape(e) {
                        Some((negated, ranges)) => Node::Class(negated, ranges),
                        None if e == 'b' => Node::WordBoundary(true),
                        None if e == 'B' => Node::WordBoundary(false),
                        None => Node::Char(literal_escape(e)?),
                    }
                }
                '*' | '+' | '?' => return Err(format!("nothing to repeat before {c}")),
                c => Node::Char(c),
            };
            out.push(self.quantified(atom)?);
        }
        Ok(out)
    }

    fn number(&mut self) -> Option<usize> {
        let mut n = String::new();
        while let Some(d) = self.chars.next_if(char::is_ascii_digit) {
            n.push(d);
        }
        n.parse().ok()
    }

    fn quantified(&mut self, atom: Node) -> Result<Node, String> {
        let (min, max) = match self.chars.peek() {
            Some('*') => (0, usize::MAX),
            Some('+') => (1, usize::MAX),
            Some('?') => (0, 1),
            Some('{') => {
                self.chars.next();
                let min = self.number().ok_or("invalid repetition")?;
                let max = match self.chars.next_if_eq(&',') {
                    Some(_) => self.number().unwrap_or(usize::MAX),
                    None => min,
                };
                if self.chars.peek() != Some(&'}') || min > max || min > 1000 {
                    return Err("invalid repetition".into());
                }
                (min, max)
            }
            _ => return Ok(atom),
        };
        self.chars.next();
        let lazy = self.chars.next_if_eq(&'?').is_some();
        if matches!(self.chars.peek(), Some('*' | '+' | '{')) {
            return Err("possessive and stacked quantifiers are not supported".into());
        }
        Ok(Node::Repeat(Box::new(atom), min, max, lazy))
    }

    fn class(&mut self) -> Result<Node, String> {
        let negated = self.chars.next_if_eq(&'^').is_some();
        let mut ranges = Vec::new();
        let mut first = true;
        loop {
            let c = self.chars.next().ok_or("unterminated class")?;
            if c == ']' && !first {
                break;
            }
            first = false;
            let low = if c == '\\' {
                let e = self.chars.next().ok_or("trailing backslash")?;
                match class_escape(e) {
                    Some((false, r)) => {
                        ranges.extend(r);
                        continue;
                    }
                    Some(_) => return Err("negated escapes in a class are not supported".into()),
                    None => literal_escape(e)?,
                }
            } else if c == '[' {
                return Err("nested classes are not supported".into());
            } else {
                c
            };
            if self.chars.next_if_eq(&'-').is_none() {
                ranges.push((low, low));
            } else if self.chars.peek() == Some(&']') {
                ranges.extend([(low, low), ('-', '-')]);
            } else {
                let mut high = self.chars.next().ok_or("unterminated class")?;
                if high == '\\' {
                    high = literal_escape(self.chars.next().ok_or("trailing backslash")?)?;
                }
                ranges.push((low, high));
            }
        }
        Ok(Node::Class(negated, ranges))
    }

    fn group(&mut self) -> Result<Node, String> {
        self.depth += 1;
        if self.depth > 32 {
            return Err("groups are nested too deeply".into());
        }
        let mut number = None;
        if self.chars.next_if_eq(&'?').is_some() {
            match self.chars.next() {
                Some(':') => {}
                Some(c @ ('<' | 'P')) => {
                    if c == 'P' && self.chars.next() != Some('<') {
                        return Err("unsupported group".into());
                    }
                    let mut name = String::new();
                    loop {
                        match self.chars.next() {
                            Some('>') => break,
                            Some(c) if c.is_alphanumeric() || c == '_' || c == '@' => name.push(c),
                            _ => return Err("unsupported group".into()),
                        }
                    }
                    number = Some(self.names.len());
                    self.names.push(name);
                }
                _ => return Err("unsupported group".into()),
            }
        }
        let inner = self.alternatives()?;
        if self.chars.next() != Some(')') {
            return Err("unbalanced parentheses".into());
        }
        self.depth -= 1;
        Ok(Node::Group(number, inner))
    }
}

struct Run<'a> {
    text: &'a [char],
    insensitive: bool,
    steps: Cell<usize>,
}

type Next<'n> = dyn Fn(usize, &mut Spans, usize) -> bool + 'n;

impl Run<'_> {
    fn same(&self, a: char, b: char) -> bool {
        a == b || self.insensitive && a.to_lowercase().eq(b.to_lowercase())
    }

    fn word(&self, at: usize) -> bool {
        self.text
            .get(at)
            .is_some_and(|c| c.is_alphanumeric() || *c == '_')
    }

    fn seq(&self, nodes: &[Node], at: usize, spans: &mut Spans, depth: usize, next: &Next) -> bool {
        let Some((node, rest)) = nodes.split_first() else {
            return next(at, spans, depth);
        };
        self.one(node, at, spans, depth + 1, &|p, s, d| {
            self.seq(rest, p, s, d, next)
        })
    }

    fn one(&self, node: &Node, at: usize, spans: &mut Spans, depth: usize, next: &Next) -> bool {
        self.steps.set(self.steps.get() + 1);
        if self.steps.get() > BUDGET || depth > MAX_DEPTH {
            return false;
        }
        let c = self.text.get(at).copied();
        match node {
            Node::Char(want) => {
                c.is_some_and(|c| self.same(c, *want)) && next(at + 1, spans, depth)
            }
            Node::Any => c.is_some_and(|c| c != '\n') && next(at + 1, spans, depth),
            Node::Class(negated, ranges) => {
                c.is_some_and(|c| {
                    let inside = |c: char| ranges.iter().any(|(a, b)| (*a..=*b).contains(&c));
                    let hit = inside(c)
                        || self.insensitive
                            && (c.to_lowercase().any(inside) || c.to_uppercase().any(inside));
                    hit != *negated
                }) && next(at + 1, spans, depth)
            }
            Node::Start => at == 0 && next(at, spans, depth),
            Node::End => at == self.text.len() && next(at, spans, depth),
            Node::WordBoundary(want) => {
                let before = at > 0 && self.word(at - 1);
                (before != self.word(at)) == *want && next(at, spans, depth)
            }
            Node::Group(number, alternatives) => alternatives.iter().any(|a| {
                self.seq(a, at, spans, depth, &|end, s, d| match number {
                    Some(n) => {
                        let old = s[*n];
                        s[*n] = Some((at, end));
                        let ok = next(end, s, d);
                        if !ok {
                            s[*n] = old;
                        }
                        ok
                    }
                    None => next(end, s, d),
                })
            }),
            Node::Repeat(inner, min, max, lazy) => {
                self.repeat(inner, (*min, *max, *lazy), 0, at, spans, depth, next)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn repeat(
        &self,
        inner: &Node,
        bounds: (usize, usize, bool),
        done: usize,
        at: usize,
        spans: &mut Spans,
        depth: usize,
        next: &Next,
    ) -> bool {
        let (min, max, lazy) = bounds;
        let more = |spans: &mut Spans| {
            done < max
                && self.one(inner, at, spans, depth + 1, &|p, s, d| {
                    p != at && self.repeat(inner, bounds, done + 1, p, s, d, next)
                })
        };
        if done < min {
            return more(spans);
        }
        // A greedy quantifier tries another repetition first, a lazy one the rest first.
        if !lazy && more(spans) {
            return true;
        }
        next(at, spans, depth) || lazy && more(spans)
    }
}

impl Regex {
    pub fn new(pattern: &str) -> Result<Regex, String> {
        let (insensitive, pattern) = match pattern.strip_prefix("(?i)") {
            Some(rest) => (true, rest),
            None => (false, pattern),
        };
        if pattern.len() > 1000 {
            return Err("the regular expression is too long".into());
        }
        let mut p = Parser {
            chars: pattern.chars().peekable(),
            names: Vec::new(),
            depth: 0,
        };
        let alternatives = p.alternatives()?;
        if p.chars.next().is_some() {
            return Err("unbalanced parentheses".into());
        }
        Ok(Regex {
            alternatives,
            insensitive,
            names: p.names,
        })
    }

    /// The named groups of the first match anywhere in `text`.
    pub fn captures(&self, text: &str) -> Option<Vec<Option<String>>> {
        let chars: Vec<char> = text.chars().collect();
        let run = Run {
            text: &chars,
            insensitive: self.insensitive,
            steps: Cell::new(0),
        };
        for start in 0..=chars.len() {
            let mut spans: Spans = vec![None; self.names.len()];
            let found = std::cell::RefCell::new(None);
            let hit = self.alternatives.iter().any(|a| {
                run.seq(a, start, &mut spans, 0, &|_, s, _| {
                    *found.borrow_mut() = Some(s.clone());
                    true
                })
            });
            if hit {
                return found.into_inner().map(|spans| {
                    spans
                        .into_iter()
                        .map(|s| s.map(|(a, b)| chars[a..b].iter().collect()))
                        .collect()
                });
            }
            if run.steps.get() > BUDGET {
                break;
            }
        }
        None
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.captures(text).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::Regex;

    #[test]
    fn matching_and_capturing() {
        let m = |p: &str, s: &str| Regex::new(p).unwrap().is_match(s);
        assert!(m("err(or)?", "an error"));
        assert!(m("(?i)ERROR|warn", "Error"));
        assert!(m("^a[0-9]{2,3}$", "a123"));
        assert!(!m("^a\\d+$", "a12b"));
        assert!(m("\\bcat\\b", "the cat sat"));
        let r = Regex::new("user=(?<user>\\w+) ms=(?P<ms>\\d+?)").unwrap();
        assert_eq!(
            r.captures("user=bo ms=42"),
            Some(vec![Some("bo".into()), Some("4".into())])
        );
        assert!(Regex::new("a(?=b)").is_err());
        assert!(Regex::new("a*+").is_err());
        assert!(!m("(a+)+b", &"a".repeat(64)));
    }
}
