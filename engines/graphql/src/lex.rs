use crate::ast::Pos;
use crate::parse::ParseError;

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Name(String),
    Int(String),
    Float(String),
    String(String),
    /// One of `! $ & ( ) ... : = @ [ ] { | }`.
    Punct(&'static str),
    End,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub pos: Pos,
    /// Byte offsets in the source.
    pub start: usize,
    pub end: usize,
}

const PUNCT: [&str; 14] = [
    "!", "$", "&", "(", ")", "...", ":", "=", "@", "[", "]", "{", "|", "}",
];

pub fn lex(source: &str) -> Result<Vec<Token>, ParseError> {
    let chars: Vec<(usize, char)> = source.char_indices().collect();
    let offset = |i: usize| chars.get(i).map_or(source.len(), |c| c.0);
    let at = |i: usize| chars.get(i).map_or('\0', |c| c.1);
    let mut out = Vec::new();
    let (mut i, mut line, mut line_start) = (0, 1u32, 0);
    while i < chars.len() {
        let c = at(i);
        match c {
            '\n' => {
                i += 1;
                line += 1;
                line_start = i;
                continue;
            }
            ' ' | '\t' | '\r' | ',' | '\u{feff}' => {
                i += 1;
                continue;
            }
            '#' => {
                while i < chars.len() && at(i) != '\n' {
                    i += 1;
                }
                continue;
            }
            _ => {}
        }
        let pos = Pos {
            line,
            column: (i - line_start + 1) as u32,
        };
        let fail = |why: &str| ParseError {
            message: why.to_string(),
            pos,
        };
        let start = i;
        let tok = if c == '_' || c.is_ascii_alphabetic() {
            while at(i) == '_' || at(i).is_ascii_alphanumeric() {
                i += 1;
            }
            Tok::Name(source[offset(start)..offset(i)].to_string())
        } else if c == '-' || c.is_ascii_digit() {
            let digits = |i: &mut usize| {
                let from = *i;
                while at(*i).is_ascii_digit() {
                    *i += 1;
                }
                *i > from
            };
            if c == '-' {
                i += 1;
            }
            if !digits(&mut i) {
                return Err(fail("Invalid number"));
            }
            let mut float = false;
            if at(i) == '.' {
                i += 1;
                float = true;
                if !digits(&mut i) {
                    return Err(fail("Invalid number"));
                }
            }
            if at(i) == 'e' || at(i) == 'E' {
                i += 1;
                float = true;
                if at(i) == '+' || at(i) == '-' {
                    i += 1;
                }
                if !digits(&mut i) {
                    return Err(fail("Invalid number"));
                }
            }
            if at(i) == '_' || at(i) == '.' || at(i).is_ascii_alphabetic() {
                return Err(fail("Invalid number"));
            }
            let text = source[offset(start)..offset(i)].to_string();
            match float {
                true => Tok::Float(text),
                false => Tok::Int(text),
            }
        } else if c == '"' {
            if at(i + 1) == '"' && at(i + 2) == '"' {
                i += 3;
                let mut raw = String::new();
                loop {
                    if i >= chars.len() {
                        return Err(fail("Unterminated string"));
                    }
                    if at(i) == '"' && at(i + 1) == '"' && at(i + 2) == '"' {
                        i += 3;
                        break;
                    }
                    if at(i) == '\\' && at(i + 1) == '"' && at(i + 2) == '"' && at(i + 3) == '"' {
                        raw.push_str("\"\"\"");
                        i += 4;
                        continue;
                    }
                    if at(i) == '\n' {
                        line += 1;
                        line_start = i + 1;
                    }
                    raw.push(at(i));
                    i += 1;
                }
                Tok::String(block_string(&raw))
            } else {
                i += 1;
                let mut s = String::new();
                loop {
                    match at(i) {
                        '"' => {
                            i += 1;
                            break;
                        }
                        '\n' | '\0' => return Err(fail("Unterminated string")),
                        '\\' => {
                            i += 1;
                            let e = at(i);
                            i += 1;
                            s.push(match e {
                                '"' | '\\' | '/' => e,
                                'b' => '\u{8}',
                                'f' => '\u{c}',
                                'n' => '\n',
                                'r' => '\r',
                                't' => '\t',
                                'u' => {
                                    let hex: String = (i..i + 4).map(at).collect();
                                    i += 4;
                                    u32::from_str_radix(&hex, 16)
                                        .ok()
                                        .and_then(char::from_u32)
                                        .ok_or_else(|| fail("Invalid unicode escape"))?
                                }
                                _ => return Err(fail("Invalid escape")),
                            });
                        }
                        other => {
                            s.push(other);
                            i += 1;
                        }
                    }
                }
                Tok::String(s)
            }
        } else {
            let rest = &source[offset(i)..];
            let p = PUNCT
                .iter()
                .find(|p| rest.starts_with(**p))
                .ok_or_else(|| fail(&format!("Unexpected character '{c}'")))?;
            i += p.len();
            Tok::Punct(p)
        };
        out.push(Token {
            tok,
            pos,
            start: offset(start),
            end: offset(i),
        });
    }
    out.push(Token {
        tok: Tok::End,
        pos: Pos {
            line,
            column: (chars.len() - line_start + 1) as u32,
        },
        start: source.len(),
        end: source.len(),
    });
    Ok(out)
}

/// Removes the common indentation and the blank first and last lines of a block string.
fn block_string(raw: &str) -> String {
    let lines: Vec<&str> = raw.split('\n').map(|l| l.trim_end_matches('\r')).collect();
    let blank = |l: &str| l.trim().is_empty();
    let indent = lines
        .iter()
        .skip(1)
        .filter(|l| !blank(l))
        .map(|l| l.len() - l.trim_start_matches([' ', '\t']).len())
        .min()
        .unwrap_or(0);
    let mut out: Vec<&str> = lines
        .iter()
        .enumerate()
        .map(|(n, l)| match n {
            0 => *l,
            _ => l.get(indent..).unwrap_or_default(),
        })
        .collect();
    while out.first().is_some_and(|l| blank(l)) {
        out.remove(0);
    }
    while out.last().is_some_and(|l| blank(l)) {
        out.pop();
    }
    out.join("\n")
}
