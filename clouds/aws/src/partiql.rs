//! PartiQL tokens and the head of a statement. The DynamoDB facade runs statements and IAM
//! judges them by verb and table, so both read them here.

#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    /// A bare word: keyword, function or attribute name.
    Word(String),
    /// A `"quoted"` name.
    Name(String),
    /// A `'quoted'` string.
    Text(String),
    Number(String),
    Symbol(&'static str),
}

impl Token {
    pub fn is(&self, keyword: &str) -> bool {
        matches!(self, Token::Word(w) if w.eq_ignore_ascii_case(keyword))
    }
}

const SYMBOLS: [&str; 22] = [
    "<<", ">>", "<>", "!=", "<=", ">=", "(", ")", "[", "]", "{", "}", ",", ".", ":", "?", "=",
    "<", ">", "+", "-", "*",
];

pub fn tokens(statement: &str) -> Option<Vec<Token>> {
    let mut out = Vec::new();
    let mut rest = statement.trim().trim_end_matches(';').trim_end();
    while let Some(first) = rest.chars().next() {
        if first.is_whitespace() {
            rest = rest.trim_start();
            continue;
        }
        if first == '\'' || first == '"' {
            // A doubled quote stands for itself.
            let mut text = String::new();
            let mut chars = rest.char_indices().skip(1).peekable();
            let end = loop {
                let (i, c) = chars.next()?;
                if c != first {
                    text.push(c);
                } else if chars.peek().is_some_and(|(_, n)| *n == first) {
                    text.push(c);
                    chars.next();
                } else {
                    break i + 1;
                }
            };
            out.push(if first == '"' {
                Token::Name(text)
            } else {
                Token::Text(text)
            });
            rest = rest.get(end..)?;
            continue;
        }
        let word = |c: char| c.is_alphanumeric() || c == '_';
        if word(first) {
            let digits = first.is_ascii_digit();
            let end = rest
                .char_indices()
                .find(|&(_, c)| !(word(c) || digits && c == '.'))
                .map_or(rest.len(), |(i, _)| i);
            let (found, after) = rest.split_at(end);
            out.push(if digits {
                Token::Number(found.to_string())
            } else {
                Token::Word(found.to_string())
            });
            rest = after;
            continue;
        }
        let symbol = SYMBOLS.iter().find(|s| rest.starts_with(**s))?;
        out.push(Token::Symbol(symbol));
        rest = rest.get(symbol.len()..)?;
    }
    Some(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Select,
    Insert,
    Update,
    Delete,
}

impl Verb {
    pub fn iam_action(self) -> &'static str {
        match self {
            Verb::Select => "dynamodb:PartiQLSelect",
            Verb::Insert => "dynamodb:PartiQLInsert",
            Verb::Update => "dynamodb:PartiQLUpdate",
            Verb::Delete => "dynamodb:PartiQLDelete",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Head {
    pub verb: Verb,
    pub table: String,
    /// The index of `"table"."index"`.
    pub index: Option<String>,
    /// Where the table name ends in the tokens.
    pub after: usize,
}

fn name(token: &Token) -> Option<String> {
    match token {
        Token::Word(w) | Token::Name(w) => Some(w.clone()),
        _ => None,
    }
}

pub fn head(t: &[Token]) -> Option<Head> {
    let first = t.first()?;
    let (verb, at) = if first.is("SELECT") {
        (Verb::Select, t.iter().position(|x| x.is("FROM"))? + 1)
    } else if first.is("INSERT") && t.get(1)?.is("INTO") {
        (Verb::Insert, 2)
    } else if first.is("UPDATE") {
        (Verb::Update, 1)
    } else if first.is("DELETE") && t.get(1)?.is("FROM") {
        (Verb::Delete, 2)
    } else {
        return None;
    };
    let table = name(t.get(at)?)?;
    let mut after = at + 1;
    let mut index = None;
    if t.get(after) == Some(&Token::Symbol(".")) {
        index = Some(name(t.get(after + 1)?)?);
        after += 2;
    }
    Some(Head {
        verb,
        table,
        index,
        after,
    })
}
