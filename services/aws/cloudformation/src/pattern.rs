//! The part of Java's regular expressions that parameter `AllowedPattern`s use: literals, `.`,
//! character classes and quantifiers. Anything else is refused rather than guessed at.

#[derive(Debug)]
enum Atom {
    Any,
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

impl Atom {
    fn matches(&self, c: char) -> bool {
        match self {
            Atom::Any => c != '\n',
            Atom::Class { negated, ranges } => {
                ranges.iter().any(|(a, b)| (*a..=*b).contains(&c)) != *negated
            }
        }
    }
}

struct Piece {
    atom: Atom,
    min: usize,
    max: usize,
}

fn escape(c: char) -> Option<(bool, Vec<(char, char)>)> {
    let digit = vec![('0', '9')];
    let word = vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')];
    let space = vec![(' ', ' '), ('\t', '\r')];
    Some(match c {
        'd' => (false, digit),
        'D' => (true, digit),
        'w' => (false, word),
        'W' => (true, word),
        's' => (false, space),
        'S' => (true, space),
        c if c.is_ascii_punctuation() => (false, vec![(c, c)]),
        _ => return None,
    })
}

fn parse(pattern: &str) -> Option<Vec<Piece>> {
    let p = pattern.strip_prefix('^').unwrap_or(pattern);
    let p = p.strip_suffix('$').unwrap_or(p);
    let mut chars = p.chars().peekable();
    let mut out: Vec<Piece> = Vec::new();
    while let Some(c) = chars.next() {
        let atom = match c {
            '.' => Atom::Any,
            '\\' => {
                let (negated, ranges) = escape(chars.next()?)?;
                Atom::Class { negated, ranges }
            }
            '[' => {
                let negated = chars.next_if_eq(&'^').is_some();
                let mut ranges = Vec::new();
                loop {
                    let mut a = chars.next()?;
                    if a == ']' {
                        break;
                    }
                    if a == '[' || (a == '&' && chars.peek() == Some(&'&')) {
                        return None;
                    }
                    if a == '\\' {
                        let (not, class) = escape(chars.next()?)?;
                        if not {
                            return None;
                        }
                        if class.len() > 1 || class[0].0 != class[0].1 {
                            ranges.extend(class);
                            continue;
                        }
                        a = class[0].0;
                    }
                    if chars.next_if_eq(&'-').is_some() {
                        match chars.next()? {
                            ']' => {
                                ranges.extend([(a, a), ('-', '-')]);
                                break;
                            }
                            '\\' => return None,
                            b => ranges.push((a, b)),
                        }
                    } else {
                        ranges.push((a, a));
                    }
                }
                Atom::Class { negated, ranges }
            }
            '*' | '+' | '?' | '{' | '(' | ')' | '|' | '^' | '$' => return None,
            c => Atom::Class {
                negated: false,
                ranges: vec![(c, c)],
            },
        };
        let (min, max) = match chars.peek() {
            Some('*') => (0, usize::MAX),
            Some('+') => (1, usize::MAX),
            Some('?') => (0, 1),
            Some('{') => {
                chars.next();
                let body: String = chars.by_ref().take_while(|c| *c != '}').collect();
                let (a, b) = body.split_once(',').unwrap_or((&body, &body));
                let max = if b.is_empty() {
                    usize::MAX
                } else {
                    b.parse().ok()?
                };
                out.push(Piece {
                    atom,
                    min: a.parse().ok()?,
                    max,
                });
                continue;
            }
            _ => {
                out.push(Piece {
                    atom,
                    min: 1,
                    max: 1,
                });
                continue;
            }
        };
        chars.next();
        out.push(Piece { atom, min, max });
    }
    Some(out)
}

/// Whether the whole of `value` matches; `None` when the pattern is beyond what is supported.
/// Positions reached are tracked as a set, so no pattern can backtrack exponentially.
pub fn matches(pattern: &str, value: &str) -> Option<bool> {
    let pieces = parse(pattern)?;
    let chars: Vec<char> = value.chars().collect();
    if chars.len() > 4096 || pieces.len() > 1024 {
        return None;
    }
    let mut at = vec![false; chars.len() + 1];
    at[0] = true;
    for piece in &pieces {
        let mut next = vec![false; chars.len() + 1];
        let mut seen = vec![usize::MAX; chars.len() + 1];
        for start in (0..=chars.len()).filter(|i| at[*i]) {
            let mut n = 0;
            let mut i = start;
            loop {
                if n >= piece.min {
                    next[i] = true;
                    // A run already walked from here with no fewer repeats left adds nothing.
                    if seen[i] <= n - piece.min {
                        break;
                    }
                    seen[i] = n - piece.min;
                }
                if n >= piece.max || i >= chars.len() || !piece.atom.matches(chars[i]) {
                    break;
                }
                n += 1;
                i += 1;
            }
        }
        at = next;
    }
    Some(at[chars.len()])
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn matches_the_supported_subset() {
        assert_eq!(matches("[A-Za-z0-9_-]{1,10}", "hnb659fds"), Some(true));
        assert_eq!(matches("[A-Za-z0-9_-]{1,10}", "elevenchars"), Some(false));
        assert_eq!(matches(r"^a\.b*c+\d?$", "a.ccc1"), Some(true));
        assert_eq!(matches("a.*z", "abc"), Some(false));
        assert_eq!(matches("(a|b)", "a"), None);
    }
}
