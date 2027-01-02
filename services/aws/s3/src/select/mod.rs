//! SelectObjectContent over CSV and JSON objects.

mod json;
mod sql;

use json::J;
use mcle_cloud_aws::eventstream;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::Body;
use mcle_sdk::{CloudError, OpOutput};
use serde_json::Value;
use sql::{Agg, Expr, Fail, Query, Row, Step};

const MAX_EXPRESSION: usize = 256 * 1024;
const MAX_INFLATED: usize = 128 * 1024 * 1024;
const MAX_CHUNK: usize = 1024 * 1024;

pub fn error(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, message.into())
        .with_code(code)
        .with_status(400)
}

fn text<'a>(v: &'a Value, default: &'a str) -> &'a str {
    v.as_str().unwrap_or(default)
}

/// A delimiter or quote: one character, or `\r\n` where a record delimiter may be two.
fn delimiter(v: &Value, default: &str, longest: usize, name: &str) -> Result<String, CloudError> {
    let d = match v.as_str() {
        None | Some("") => default,
        Some(d) => d,
    };
    if d.chars().count() > longest {
        return Err(error(
            "InvalidRequestParameter",
            format!("{name} is longer than {longest} characters"),
        ));
    }
    Ok(d.into())
}

fn one_of(v: &Value, allowed: &[&str], name: &str) -> Result<usize, CloudError> {
    let given = text(v, allowed[0]);
    allowed
        .iter()
        .position(|a| a.eq_ignore_ascii_case(given))
        .ok_or_else(|| {
            error(
                "InvalidRequestParameter",
                format!("{name} must be one of {}", allowed.join(", ")),
            )
        })
}

enum Input {
    Csv(CsvInput),
    Json,
}

struct CsvInput {
    field: char,
    record: String,
    quote: char,
    escape: char,
    comment: char,
    /// 0 none, 1 use, 2 ignore.
    header: usize,
    quoted_records: bool,
}

enum Output {
    Csv {
        field: String,
        record: String,
        quote: char,
        escape: char,
        always: bool,
    },
    Json {
        record: String,
    },
}

struct Request {
    query: Query,
    input: Input,
    gzip: bool,
    output: Output,
    progress: bool,
}

fn first(s: &str) -> char {
    s.chars().next().unwrap_or_default()
}

fn request(raw: &[u8]) -> Result<Request, CloudError> {
    let doc = mcle_cloud_aws::xml::parse(raw)
        .map_err(|_| error("MalformedXML", "The request body is not well formed"))?;
    let r = &doc["SelectObjectContentRequest"];
    let has = |v: &Value, k: &str| v.get(k).is_some();
    let expression = r["Expression"]
        .as_str()
        .filter(|e| !e.trim().is_empty())
        .ok_or_else(|| error("MissingRequiredParameter", "Expression is required"))?;
    if expression.len() > MAX_EXPRESSION {
        return Err(error(
            "ExpressionTooLong",
            "The SQL expression is longer than 256 KB",
        ));
    }
    if r["ExpressionType"] != "SQL" {
        return Err(error("InvalidExpressionType", "ExpressionType must be SQL"));
    }
    if has(r, "ScanRange") {
        return Err(error(
            "UnsupportedScanRangeInput",
            "MCLE does not support ScanRange",
        ));
    }
    let i = &r["InputSerialization"];
    let input = match (has(i, "CSV"), has(i, "JSON"), has(i, "Parquet")) {
        (true, false, false) => {
            let c = &i["CSV"];
            Input::Csv(CsvInput {
                field: first(&delimiter(&c["FieldDelimiter"], ",", 1, "FieldDelimiter")?),
                record: delimiter(&c["RecordDelimiter"], "\n", 2, "RecordDelimiter")?,
                quote: first(&delimiter(&c["QuoteCharacter"], "\"", 1, "QuoteCharacter")?),
                escape: first(&delimiter(
                    &c["QuoteEscapeCharacter"],
                    "\"",
                    1,
                    "QuoteEscapeCharacter",
                )?),
                comment: first(&delimiter(&c["Comments"], "#", 1, "Comments")?),
                header: one_of(
                    &c["FileHeaderInfo"],
                    &["NONE", "USE", "IGNORE"],
                    "FileHeaderInfo",
                )?,
                quoted_records: text(&c["AllowQuotedRecordDelimiter"], "false") == "true",
            })
        }
        (false, true, false) => {
            one_of(&i["JSON"]["Type"], &["DOCUMENT", "LINES"], "JSON.Type")?;
            Input::Json
        }
        (false, false, true) => {
            return Err(error(
                "InvalidDataSource",
                "MCLE does not query Parquet objects",
            ))
        }
        _ => {
            return Err(error(
                "InvalidDataSource",
                "InputSerialization takes exactly one of CSV, JSON or Parquet",
            ))
        }
    };
    let gzip = match one_of(
        &i["CompressionType"],
        &["NONE", "GZIP", "BZIP2"],
        "CompressionType",
    )? {
        0 => false,
        1 => true,
        _ => {
            return Err(error(
                "InvalidCompressionFormat",
                "MCLE does not read BZIP2 objects",
            ))
        }
    };
    let o = &r["OutputSerialization"];
    let output = match (has(o, "CSV"), has(o, "JSON")) {
        (true, false) => {
            let c = &o["CSV"];
            Output::Csv {
                field: delimiter(&c["FieldDelimiter"], ",", 1, "FieldDelimiter")?,
                record: delimiter(&c["RecordDelimiter"], "\n", 2, "RecordDelimiter")?,
                quote: first(&delimiter(&c["QuoteCharacter"], "\"", 1, "QuoteCharacter")?),
                escape: first(&delimiter(
                    &c["QuoteEscapeCharacter"],
                    "\"",
                    1,
                    "QuoteEscapeCharacter",
                )?),
                always: one_of(&c["QuoteFields"], &["ASNEEDED", "ALWAYS"], "QuoteFields")? == 1,
            }
        }
        (false, true) => Output::Json {
            record: delimiter(&o["JSON"]["RecordDelimiter"], "\n", 2, "RecordDelimiter")?,
        },
        _ => {
            return Err(error(
                "MissingRequiredParameter",
                "OutputSerialization takes exactly one of CSV or JSON",
            ))
        }
    };
    let query = sql::parse(expression).map_err(fail)?;
    if matches!(input, Input::Csv(_)) && !query.from.is_empty() {
        return Err(error(
            "ParseUnsupportedSyntax",
            "A path after S3Object is only allowed for JSON",
        ));
    }
    Ok(Request {
        query,
        input,
        gzip,
        output,
        progress: text(&r["RequestProgress"]["Enabled"], "false") == "true",
    })
}

fn fail((code, message): Fail) -> CloudError {
    error(code, message)
}

/// The records of a CSV object as rows of named strings.
fn csv_records(text: &str, c: &CsvInput) -> Result<(Vec<J>, Vec<String>), CloudError> {
    let bad = |m: &str| error("CSVParsingError", m);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut started = false;
    let mut rest = text;
    while let Some(ch) = rest.chars().next() {
        let mut used = ch.len_utf8();
        if quoted {
            let after = &rest[used..];
            if ch == c.escape && after.starts_with(c.quote) {
                field.push(c.quote);
                used += c.quote.len_utf8();
            } else if ch == c.quote {
                quoted = false;
            } else {
                if !c.quoted_records && rest.starts_with(&c.record) {
                    return Err(bad(
                        "A quoted field holds the record delimiter; set AllowQuotedRecordDelimiter",
                    ));
                }
                field.push(ch);
            }
        } else if rest.starts_with(&c.record) {
            used = c.record.len();
            if started {
                // Files written with CRLF are read with the default delimiter.
                if c.record == "\n" && field.ends_with('\r') {
                    field.pop();
                }
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                started = false;
            }
        } else if !started && ch == c.comment {
            used = rest
                .find(&c.record)
                .map_or(rest.len(), |at| at + c.record.len());
        } else if ch == '\r' && c.record == "\n" && !started && rest[1..].starts_with('\n') {
            // An empty CRLF line.
        } else {
            started = true;
            if ch == c.field {
                row.push(std::mem::take(&mut field));
            } else if ch == c.quote && field.is_empty() {
                quoted = true;
            } else {
                field.push(ch);
            }
        }
        rest = &rest[used..];
    }
    if quoted {
        return Err(bad("A quoted field is not closed"));
    }
    if started {
        row.push(field);
        rows.push(row);
    }
    let mut rows = rows.into_iter();
    let header = match c.header {
        0 => None,
        1 => rows.next(),
        _ => {
            rows.next();
            None
        }
    };
    let records = rows
        .map(|row| {
            J::Obj(
                row.into_iter()
                    .enumerate()
                    .map(|(i, v)| {
                        let name = header
                            .as_ref()
                            .and_then(|h| h.get(i).cloned())
                            .unwrap_or_else(|| format!("_{}", i + 1));
                        (name, J::Str(v))
                    })
                    .collect(),
            )
        })
        .collect();
    Ok((records, header.unwrap_or_default()))
}

/// Follows the FROM path: a leading `[*]` stands for the object's values themselves.
fn source(values: Vec<J>, path: &[Step]) -> Result<Vec<J>, CloudError> {
    let path = match path {
        [Step::Each, rest @ ..] => rest,
        all => all,
    };
    let mut current = values;
    for step in path {
        let mut next = Vec::new();
        for value in current {
            match (step, value) {
                (Step::Name { name, exact }, J::Obj(members)) => {
                    next.extend(
                        members
                            .into_iter()
                            .find(|(k, _)| k == name || (!exact && k.eq_ignore_ascii_case(name)))
                            .map(|(_, v)| v),
                    );
                }
                (Step::Index(i), J::Arr(items)) => next.extend(items.into_iter().nth(*i)),
                (Step::Each, J::Arr(items)) => next.extend(items),
                _ => {}
            }
        }
        current = next;
    }
    Ok(current)
}

#[derive(Default)]
struct Total {
    count: u64,
    sum: Option<J>,
    best: Option<J>,
}

impl Total {
    fn add(&mut self, kind: Agg, value: Option<J>) -> Result<(), Fail> {
        let Some(value) = value.filter(|v| *v != J::Null) else {
            return Ok(());
        };
        self.count += 1;
        match kind {
            Agg::Count => {}
            Agg::Sum | Agg::Avg => {
                let zero = J::Num("0".into());
                self.sum = Some(sql::arithmetic(
                    "+",
                    self.sum.as_ref().unwrap_or(&zero),
                    &value,
                )?);
            }
            Agg::Min | Agg::Max => {
                if !matches!(value, J::Num(_)) {
                    return Err((
                        "InvalidDataType",
                        "MIN and MAX take numbers; CAST a string first".into(),
                    ));
                }
                let better = match &self.best {
                    None => true,
                    Some(best) => {
                        let order = sql::compare(&value, best)?;
                        if matches!(kind, Agg::Min) {
                            order.is_lt()
                        } else {
                            order.is_gt()
                        }
                    }
                };
                if better {
                    self.best = Some(value);
                }
            }
        }
        Ok(())
    }

    fn result(self, kind: Agg) -> Result<J, Fail> {
        Ok(match kind {
            Agg::Count => J::Num(self.count.to_string()),
            Agg::Sum => self.sum.unwrap_or(J::Null),
            Agg::Min | Agg::Max => self.best.unwrap_or(J::Null),
            Agg::Avg => match self.sum {
                Some(sum) => {
                    let count = J::Num(format!("{:?}", self.count as f64));
                    sql::arithmetic("/", &sum, &count)?
                }
                None => J::Null,
            },
        })
    }
}

/// The selected records, each a list of named values.
fn run(
    query: &Query,
    records: &[J],
    header: Option<&[String]>,
) -> Result<Vec<Vec<(String, J)>>, Fail> {
    let mut out = Vec::new();
    let limit = query.limit.unwrap_or(usize::MAX);
    let columns = query.columns.as_deref().unwrap_or_default();
    let mut totals: Vec<Total> = columns.iter().map(|_| Total::default()).collect();
    let aggregates = query.aggregates();
    for value in records {
        if !aggregates && out.len() >= limit {
            break;
        }
        let row = Row {
            value,
            header,
            alias: query.alias.as_deref(),
        };
        if let Some(filter) = &query.filter {
            if row.truth(filter)? != Some(true) {
                continue;
            }
        }
        if aggregates {
            for ((e, _), total) in columns.iter().zip(&mut totals) {
                let Expr::Agg(kind, argument) = e else {
                    continue;
                };
                match argument {
                    None => total.count += 1,
                    Some(a) => total.add(*kind, row.eval(a)?)?,
                }
            }
            continue;
        }
        if query.columns.is_none() {
            out.push(match value {
                J::Obj(members) => members.clone(),
                other => vec![("_1".into(), other.clone())],
            });
            continue;
        }
        let mut record = Vec::with_capacity(columns.len());
        for (i, (e, alias)) in columns.iter().enumerate() {
            let (value, found) = match e {
                Expr::Column(path) => row
                    .column(path)?
                    .map_or((None, None), |(v, name)| (Some(v), name)),
                e => (row.eval(e)?, None),
            };
            let name = alias
                .clone()
                .or(found)
                .unwrap_or_else(|| format!("_{}", i + 1));
            // A missing value is left out of a JSON record and empty in a CSV one.
            match value {
                Some(v) => record.push((name, v)),
                None if header.is_some() => record.push((name, J::Null)),
                None => {}
            }
        }
        out.push(record);
    }
    if aggregates && limit > 0 {
        let mut record = Vec::new();
        for (i, ((e, alias), total)) in columns.iter().zip(totals).enumerate() {
            if let Expr::Agg(kind, _) = e {
                let name = alias.clone().unwrap_or_else(|| format!("_{}", i + 1));
                record.push((name, total.result(*kind)?));
            }
        }
        out.push(record);
    }
    Ok(out)
}

fn write(records: Vec<Vec<(String, J)>>, output: &Output) -> String {
    let mut out = String::new();
    for record in records {
        match output {
            Output::Json { record: end } => {
                J::Obj(record).write(&mut out);
                out.push_str(end);
            }
            Output::Csv {
                field,
                record: end,
                quote,
                escape,
                always,
            } => {
                for (i, (_, value)) in record.iter().enumerate() {
                    if i > 0 {
                        out.push_str(field);
                    }
                    let mut text = String::new();
                    match value {
                        J::Str(s) => text.push_str(s),
                        J::Null => {}
                        other => other.write(&mut text),
                    }
                    if *always
                        || text.contains(field.as_str())
                        || text.contains([*quote, '\r', '\n'])
                        || text.contains(end.as_str())
                    {
                        out.push(*quote);
                        out.push_str(&text.replace(*quote, &format!("{escape}{quote}")));
                        out.push(*quote);
                    } else {
                        out.push_str(&text);
                    }
                }
                out.push_str(end);
            }
        }
    }
    out
}

/// Runs the request in `body` over `object`, answering with the event stream.
pub fn select(body: &[u8], object: &[u8]) -> Result<OpOutput, CloudError> {
    let r = request(body)?;
    let inflated;
    let data = if r.gzip {
        inflated = mcle_wire_gzip::gunzip(object, MAX_INFLATED)
            .map_err(|e| error("InvalidCompressionFormat", e))?;
        &inflated
    } else {
        object
    };
    let content = std::str::from_utf8(data)
        .map_err(|_| error("InvalidTextEncoding", "The object is not UTF-8 text"))?;
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let (records, header) = match &r.input {
        Input::Csv(c) => {
            let (records, header) = csv_records(content, c)?;
            (records, Some(header))
        }
        Input::Json => {
            let values = json::values(content).map_err(|e| error("JSONParsingError", e))?;
            (source(values, &r.query.from)?, None)
        }
    };
    let result = write(
        run(&r.query, &records, header.as_deref()).map_err(fail)?,
        &r.output,
    );

    let sizes = |name: &str| {
        format!(
            "<{name}><BytesScanned>{}</BytesScanned><BytesProcessed>{}</BytesProcessed><BytesReturned>{}</BytesReturned></{name}>",
            object.len(),
            data.len(),
            result.len()
        )
    };
    let mut out = Vec::new();
    for chunk in result.as_bytes().chunks(MAX_CHUNK) {
        eventstream::raw_event(&mut out, "Records", Some("application/octet-stream"), chunk);
    }
    if r.progress {
        let progress = sizes("Progress");
        eventstream::raw_event(&mut out, "Progress", Some("text/xml"), progress.as_bytes());
    }
    eventstream::raw_event(
        &mut out,
        "Stats",
        Some("text/xml"),
        sizes("Stats").as_bytes(),
    );
    eventstream::raw_event(&mut out, "End", None, b"");
    Ok(OpOutput {
        status: 200,
        headers: vec![],
        body: Body::Bytes {
            content_type: eventstream::CONTENT_TYPE.into(),
            data: out.into(),
        },
    })
}
