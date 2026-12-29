//! The part of `GetPartitions` expressions MCLE evaluates: comparisons of a partition key with a
//! literal, joined with `AND`, `OR` and parentheses.

#[derive(Debug, PartialEq)]
pub enum Expr {
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Compare(String, &'static str, String),
}

const MAX_DEPTH: usize = 64;
/// The longest expression the service takes.
const MAX_LENGTH: usize = 2048;

#[derive(Debug, PartialEq)]
enum Token {
    Word(String),
    Literal(String),
    Op(&'static str),
}

fn lex(text: &str) -> Option<Vec<Token>> {
    let c: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch == '\'' {
            let end = i + 1 + c[i + 1..].iter().position(|x| *x == '\'')?;
            out.push(Token::Literal(c[i + 1..end].iter().collect()));
            i = end + 1;
        } else if ch.is_ascii_digit() || ch == '-' {
            let start = i;
            i += 1;
            while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.') {
                i += 1;
            }
            out.push(Token::Literal(c[start..i].iter().collect()));
        } else if ch.is_alphabetic() || ch == '_' || ch == '`' || ch == '"' {
            let start = i;
            i += 1;
            while i < c.len() && (c[i].is_alphanumeric() || "_`\"".contains(c[i])) {
                i += 1;
            }
            let word: String = c[start..i].iter().collect();
            out.push(Token::Word(word.trim_matches(['`', '"']).to_string()));
        } else {
            let two: String = c[i..(i + 2).min(c.len())].iter().collect();
            let op = ["!=", "<>", "<=", ">="]
                .into_iter()
                .find(|o| *o == two)
                .or_else(|| {
                    ["=", "<", ">", "(", ")"]
                        .into_iter()
                        .find(|o| o.starts_with(ch))
                })?;
            i += op.len();
            out.push(Token::Op(op));
        }
    }
    Some(out)
}

struct Parser {
    tokens: std::iter::Peekable<std::vec::IntoIter<Token>>,
    depth: usize,
}

impl Parser {
    fn keyword(&mut self, want: &str) -> bool {
        self.tokens
            .next_if(|t| matches!(t, Token::Word(w) if w.eq_ignore_ascii_case(want)))
            .is_some()
    }

    fn or(&mut self) -> Option<Expr> {
        let mut left = self.and()?;
        while self.keyword("OR") {
            left = Expr::Or(Box::new(left), Box::new(self.and()?));
        }
        Some(left)
    }

    fn and(&mut self) -> Option<Expr> {
        let mut left = self.atom()?;
        while self.keyword("AND") {
            left = Expr::And(Box::new(left), Box::new(self.atom()?));
        }
        Some(left)
    }

    fn atom(&mut self) -> Option<Expr> {
        match self.tokens.next()? {
            Token::Op("(") => {
                self.depth += 1;
                if self.depth > MAX_DEPTH {
                    return None;
                }
                let e = self.or()?;
                self.depth -= 1;
                (self.tokens.next()? == Token::Op(")")).then_some(e)
            }
            Token::Word(column) => {
                let Token::Op(op) = self.tokens.next()? else {
                    return None;
                };
                if matches!(op, "(" | ")") {
                    return None;
                }
                let Token::Literal(value) = self.tokens.next()? else {
                    return None;
                };
                Some(Expr::Compare(column, op, value))
            }
            _ => None,
        }
    }
}

pub fn parse(text: &str) -> Option<Expr> {
    if text.chars().count() > MAX_LENGTH {
        return None;
    }
    let mut p = Parser {
        tokens: lex(text)?.into_iter().peekable(),
        depth: 0,
    };
    let e = p.or()?;
    p.tokens.next().is_none().then_some(e)
}

impl Expr {
    /// `value_of` gives a column's value and whether the column is numeric; `None` for a
    /// column that is not a partition key.
    pub fn holds(&self, value_of: &dyn Fn(&str) -> Option<(String, bool)>) -> Option<bool> {
        Some(match self {
            Expr::And(a, b) => a.holds(value_of)? & b.holds(value_of)?,
            Expr::Or(a, b) => a.holds(value_of)? | b.holds(value_of)?,
            Expr::Compare(column, op, want) => {
                let (have, numeric) = value_of(column)?;
                let order = if numeric {
                    have.parse::<f64>()
                        .ok()?
                        .partial_cmp(&want.parse::<f64>().ok()?)?
                } else {
                    have.as_str().cmp(want.as_str())
                };
                match *op {
                    "=" => order.is_eq(),
                    "!=" | "<>" => order.is_ne(),
                    "<" => order.is_lt(),
                    ">" => order.is_gt(),
                    "<=" => order.is_le(),
                    ">=" => order.is_ge(),
                    _ => return None,
                }
            }
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn comparisons_hold_or_are_rejected() {
        let row = |c: &str| match c {
            "year" => Some(("2024".to_string(), true)),
            "region" => Some(("eu".to_string(), false)),
            _ => None,
        };
        let holds = |e: &str| parse(e).unwrap().holds(&row);
        assert_eq!(holds("year >= 999 AND region = 'eu'"), Some(true));
        assert_eq!(
            holds("(year < 2000 or region <> 'eu') and year = 2024"),
            Some(false)
        );
        assert_eq!(holds("month = 1"), None);
        assert!(parse(&format!("a = 1{}", " and a = 1".repeat(100_000))).is_none());
        for bad in ["region LIKE 'e%'", "year IN (1)", "year =", "region = eu"] {
            assert!(parse(bad).is_none(), "{bad}");
        }
    }
}
