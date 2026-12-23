//! Table DDL (`CREATE TABLE`, `ALTER TABLE`), schemas in the API's JSON form, and checking
//! row values against them.

use crate::sql::{Tok, P};
use serde_json::{json, Map, Value};

#[derive(Clone, Debug, PartialEq)]
pub enum Ty {
    Integer,
    Long,
    Float,
    Double,
    Number,
    String,
    Boolean,
    Binary,
    Timestamp(u8),
    Json,
    Array(Box<Ty>),
    Map(Box<Ty>),
    Record(Vec<(String, Ty)>),
    Enum(Vec<String>),
}

impl Ty {
    pub fn name(&self) -> String {
        match self {
            Ty::Integer => "INTEGER".into(),
            Ty::Long => "LONG".into(),
            Ty::Float => "FLOAT".into(),
            Ty::Double => "DOUBLE".into(),
            Ty::Number => "NUMBER".into(),
            Ty::String => "STRING".into(),
            Ty::Boolean => "BOOLEAN".into(),
            Ty::Binary => "BINARY".into(),
            Ty::Timestamp(p) => format!("TIMESTAMP({p})"),
            Ty::Json => "JSON".into(),
            Ty::Array(t) => format!("ARRAY({})", t.name()),
            Ty::Map(t) => format!("MAP({})", t.name()),
            Ty::Record(f) => format!(
                "RECORD({})",
                f.iter()
                    .map(|(n, t)| format!("{n} {}", t.name()))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Ty::Enum(v) => format!("ENUM({})", v.join(", ")),
        }
    }

    /// Checks `v` against the type and returns it in canonical form.
    pub fn check(&self, col: &str, v: &Value) -> Result<Value, String> {
        let bad = || {
            format!(
                "Invalid value for column {col} of type {}: {v}",
                self.name()
            )
        };
        Ok(match (self, v) {
            (_, Value::Null) => Value::Null,
            (Ty::Integer, Value::Number(n)) => {
                let i = n
                    .as_i64()
                    .filter(|i| i32::try_from(*i).is_ok())
                    .ok_or_else(bad)?;
                json!(i)
            }
            (Ty::Long, Value::Number(n)) => json!(n.as_i64().ok_or_else(bad)?),
            (Ty::Float | Ty::Double | Ty::Number, Value::Number(_)) => v.clone(),
            (Ty::String | Ty::Binary | Ty::Timestamp(_), Value::String(_)) => v.clone(),
            (Ty::Boolean, Value::Bool(_)) => v.clone(),
            (Ty::Json, _) => v.clone(),
            (Ty::Array(t), Value::Array(a)) => Value::Array(
                a.iter()
                    .map(|x| t.check(col, x))
                    .collect::<Result<_, _>>()?,
            ),
            (Ty::Map(t), Value::Object(o)) => Value::Object(
                o.iter()
                    .map(|(k, x)| t.check(col, x).map(|x| (k.clone(), x)))
                    .collect::<Result<_, _>>()?,
            ),
            (Ty::Record(fields), Value::Object(o)) => {
                let mut out = Map::new();
                for (n, t) in fields {
                    out.insert(n.clone(), t.check(col, o.get(n).unwrap_or(&Value::Null))?);
                }
                Value::Object(out)
            }
            (Ty::Enum(vals), Value::String(s)) if vals.contains(s) => v.clone(),
            _ => return Err(bad()),
        })
    }

    /// A key value given as text in `GetRow` and `DeleteRow` (`id:5`).
    pub fn parse_key(&self, s: &str) -> Option<Value> {
        match self {
            Ty::Integer | Ty::Long => s.parse::<i64>().ok().map(|i| json!(i)),
            Ty::Float | Ty::Double | Ty::Number => s.parse::<f64>().ok().map(|f| {
                if f.fract() == 0.0 && !s.contains('.') {
                    json!(f as i64)
                } else {
                    json!(f)
                }
            }),
            Ty::Boolean => s.parse::<bool>().ok().map(|b| json!(b)),
            _ => Some(json!(s)),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Column {
    pub name: String,
    pub ty: Ty,
    pub nullable: bool,
    pub default: Option<Value>,
    pub uuid: bool,
    pub generated: bool,
    pub identity: bool,
}

#[derive(Clone, Debug)]
pub struct Schema {
    pub columns: Vec<Column>,
    pub primary: Vec<String>,
    pub shard: Vec<String>,
    /// Default time to live, in hours.
    pub ttl_hours: Option<u64>,
}

impl Schema {
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
    }

    pub fn to_json(&self) -> Value {
        let mut s = json!({
            "columns": self.columns.iter().map(|c| json!({
                "name": c.name,
                "type": c.ty.name(),
                "isNullable": c.nullable,
                "defaultValue": c.default.as_ref().map(|d| match d { Value::String(s) => s.clone(), v => v.to_string() }),
                "isAsUuid": c.uuid,
                "isGenerated": c.generated,
            })).collect::<Vec<_>>(),
            "primaryKey": self.primary,
            "shardKey": self.shard,
            "ttl": self.ttl_hours.map_or(0, |h| h.div_ceil(24)),
        });
        if let Some(c) = self.columns.iter().find(|c| c.identity) {
            s["identity"] = json!({"columnName": c.name, "isAlways": !c.nullable, "isNull": false});
        }
        s
    }

    /// The canonical stored row: every column in order, checked, defaults applied.
    pub fn row(&self, v: &Value, exact: bool) -> Result<Map<String, Value>, String> {
        let o = v.as_object().ok_or("A row value must be a JSON object")?;
        if exact {
            if let Some(k) = o.keys().find(|k| self.column(k).is_none()) {
                return Err(format!("Field {k} is not a column of the table"));
            }
        }
        let mut out = Map::new();
        for c in &self.columns {
            let given = o
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&c.name))
                .map(|(_, v)| v.clone());
            let val = match given {
                Some(v) if !v.is_null() => c.ty.check(&c.name, &v)?,
                _ => c.default.clone().unwrap_or(Value::Null),
            };
            if val.is_null() && !c.nullable && !c.generated {
                return Err(format!("Column {} may not be null", c.name));
            }
            out.insert(c.name.clone(), val);
        }
        Ok(out)
    }

    pub fn key_of(&self, row: &Map<String, Value>) -> Result<(Value, Value), String> {
        let get = |cols: &[String]| -> Result<Value, String> {
            cols.iter()
                .map(|c| {
                    row.get(c)
                        .filter(|v| !v.is_null())
                        .cloned()
                        .ok_or_else(|| format!("Primary key column {c} is missing"))
                })
                .collect::<Result<Vec<_>, _>>()
                .map(Value::Array)
        };
        Ok((get(&self.shard)?, get(&self.primary)?))
    }
}

fn ttl(p: &mut P) -> Result<u64, String> {
    let n = match p.peek() {
        Some(Tok::Num(n)) => n.parse::<u64>().map_err(|_| "Invalid TTL")?,
        _ => return Err(format!("Expected a TTL at {}", p.here())),
    };
    p.i += 1;
    Ok(if p.eat_kw("DAYS") || p.eat_kw("DAY") {
        n * 24
    } else if p.eat_kw("HOURS") || p.eat_kw("HOUR") {
        n
    } else {
        return Err(format!("Expected DAYS or HOURS at {}", p.here()));
    })
}

pub fn ty(p: &mut P) -> Result<Ty, String> {
    let w = p.ident()?.to_ascii_uppercase();
    Ok(match w.as_str() {
        "INTEGER" => Ty::Integer,
        "LONG" => Ty::Long,
        "FLOAT" => Ty::Float,
        "DOUBLE" => Ty::Double,
        "NUMBER" => Ty::Number,
        "STRING" => Ty::String,
        "BOOLEAN" => Ty::Boolean,
        "JSON" => Ty::Json,
        "BINARY" => {
            if p.eat("(") {
                while !p.eat(")") {
                    if p.peek().is_none() {
                        return Err("Expected ) after BINARY(".into());
                    }
                    p.i += 1;
                }
            }
            Ty::Binary
        }
        "TIMESTAMP" => {
            let mut prec = 9;
            if p.eat("(") {
                if let Some(Tok::Num(n)) = p.peek() {
                    prec = n.parse().unwrap_or(9);
                    p.i += 1;
                }
                p.expect(")")?;
            }
            Ty::Timestamp(prec)
        }
        "ARRAY" | "MAP" => {
            p.expect("(")?;
            let inner = Box::new(p.nested(ty)?);
            p.expect(")")?;
            if w == "ARRAY" {
                Ty::Array(inner)
            } else {
                Ty::Map(inner)
            }
        }
        "RECORD" => {
            p.expect("(")?;
            let mut f = Vec::new();
            loop {
                let n = p.ident()?;
                f.push((n, p.nested(ty)?));
                if !p.eat(",") {
                    break;
                }
            }
            p.expect(")")?;
            Ty::Record(f)
        }
        "ENUM" => {
            p.expect("(")?;
            let mut v = vec![p.ident()?];
            while p.eat(",") {
                v.push(p.ident()?);
            }
            p.expect(")")?;
            Ty::Enum(v)
        }
        _ => return Err(format!("Unknown type {w}")),
    })
}

pub fn parse_type(s: &str) -> Result<Ty, String> {
    let mut p = P::new(s)?;
    let t = ty(&mut p)?;
    p.done()?;
    Ok(t)
}

fn literal(p: &mut P) -> Result<Value, String> {
    let neg = p.eat("-");
    let v = match p.peek().cloned() {
        Some(Tok::Num(n)) => n
            .parse::<i64>()
            .map(|i| json!(if neg { -i } else { i }))
            .or_else(|_| n.parse::<f64>().map(|f| json!(if neg { -f } else { f })))
            .map_err(|_| "Invalid default")?,
        Some(Tok::Str(s)) => json!(s),
        Some(Tok::Ident(w)) if w.eq_ignore_ascii_case("true") => json!(true),
        Some(Tok::Ident(w)) if w.eq_ignore_ascii_case("false") => json!(false),
        Some(Tok::Ident(w)) => json!(w),
        _ => return Err(format!("Expected a default value at {}", p.here())),
    };
    p.i += 1;
    Ok(v)
}

fn column(p: &mut P) -> Result<Column, String> {
    let name = p.ident()?;
    let ty = ty(p)?;
    let mut c = Column {
        name,
        ty,
        nullable: true,
        default: None,
        uuid: false,
        generated: false,
        identity: false,
    };
    loop {
        if p.eat_kw("NOT") {
            p.expect_kw("NULL")?;
            c.nullable = false;
        } else if p.eat_kw("DEFAULT") {
            c.default = Some(literal(p)?);
        } else if p.eat_kw("COMMENT") {
            literal(p)?;
        } else if p.eat_kw("AS") {
            p.expect_kw("UUID")?;
            c.uuid = true;
        } else if p.eat_kw("GENERATED") {
            let always = p.eat_kw("ALWAYS");
            if !always {
                p.expect_kw("BY")?;
                p.expect_kw("DEFAULT")?;
                if p.eat_kw("ON") {
                    p.expect_kw("NULL")?;
                }
            }
            c.generated = true;
            if p.eat_kw("AS") {
                p.expect_kw("IDENTITY")?;
                c.identity = true;
                c.nullable = !always;
                if p.eat("(") {
                    let mut depth = 1;
                    while depth > 0 {
                        if p.eat("(") {
                            depth += 1;
                        } else if p.eat(")") {
                            depth -= 1;
                        } else if p.peek().is_none() {
                            return Err("Unterminated identity options".into());
                        } else {
                            p.i += 1;
                        }
                    }
                }
            }
        } else {
            return Ok(c);
        }
    }
}

pub enum Ddl {
    Create {
        name: String,
        if_not_exists: bool,
        schema: Schema,
    },
    Alter {
        name: String,
        add: Vec<Column>,
        drop: Vec<String>,
        ttl_hours: Option<u64>,
    },
}

pub fn parse(src: &str) -> Result<Ddl, String> {
    let mut p = P::new(src)?;
    let out = if p.eat_kw("CREATE") {
        p.expect_kw("TABLE")?;
        let if_not_exists = p.eat_kw("IF");
        if if_not_exists {
            p.expect_kw("NOT")?;
            p.expect_kw("EXISTS")?;
        }
        let name = p.ident()?;
        p.expect("(")?;
        let mut columns = Vec::new();
        let (mut primary, mut shard) = (Vec::new(), Vec::new());
        loop {
            if p.eat_kw("PRIMARY") {
                p.expect_kw("KEY")?;
                p.expect("(")?;
                loop {
                    if p.eat_kw("SHARD") {
                        p.expect("(")?;
                        loop {
                            shard.push(p.ident()?);
                            if !p.eat(",") {
                                break;
                            }
                        }
                        p.expect(")")?;
                        primary.extend(shard.iter().cloned());
                    } else {
                        primary.push(p.ident()?);
                    }
                    if !p.eat(",") {
                        break;
                    }
                }
                p.expect(")")?;
            } else {
                columns.push(column(&mut p)?);
            }
            if !p.eat(",") {
                break;
            }
        }
        p.expect(")")?;
        let ttl_hours = if p.eat_kw("USING") {
            p.expect_kw("TTL")?;
            Some(ttl(&mut p)?)
        } else {
            None
        };
        if primary.is_empty() {
            return Err("The table must have a primary key".into());
        }
        if shard.is_empty() {
            shard = primary.clone();
        }
        let mut schema = Schema {
            columns,
            primary,
            shard,
            ttl_hours,
        };
        for k in schema.primary.clone() {
            let c = schema
                .columns
                .iter_mut()
                .find(|c| c.name.eq_ignore_ascii_case(&k))
                .ok_or_else(|| format!("Primary key column {k} is not defined"))?;
            if matches!(
                c.ty,
                Ty::Json | Ty::Array(_) | Ty::Map(_) | Ty::Record(_) | Ty::Binary
            ) {
                return Err(format!(
                    "Column {k} of type {} cannot be a primary key",
                    c.ty.name()
                ));
            }
            c.nullable = false;
        }
        Ddl::Create {
            name,
            if_not_exists,
            schema,
        }
    } else if p.eat_kw("ALTER") {
        p.expect_kw("TABLE")?;
        let name = p.ident()?;
        let (mut add, mut drop, mut ttl_hours) = (Vec::new(), Vec::new(), None);
        if p.eat_kw("USING") {
            p.expect_kw("TTL")?;
            ttl_hours = Some(ttl(&mut p)?);
        } else {
            p.expect("(")?;
            loop {
                if p.eat_kw("ADD") {
                    add.push(column(&mut p)?);
                } else if p.eat_kw("DROP") {
                    drop.push(p.ident()?);
                } else {
                    return Err(format!("Expected ADD or DROP at {}", p.here()));
                }
                if !p.eat(",") {
                    break;
                }
            }
            p.expect(")")?;
        }
        Ddl::Alter {
            name,
            add,
            drop,
            ttl_hours,
        }
    } else {
        return Err(format!(
            "Expected CREATE TABLE or ALTER TABLE at {}",
            p.here()
        ));
    };
    p.done()?;
    Ok(out)
}

/// Reads back a schema stored in the API's JSON form.
pub fn from_json(s: &Value) -> Result<Schema, String> {
    let columns = s["columns"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let ty = parse_type(c["type"].as_str().unwrap_or("JSON"))?;
            let default = c["defaultValue"].as_str().map(|d| match &ty {
                Ty::String | Ty::Enum(_) | Ty::Timestamp(_) => json!(d),
                _ => serde_json::from_str(d).unwrap_or(json!(d)),
            });
            Ok(Column {
                name: c["name"].as_str().unwrap_or_default().to_string(),
                ty,
                nullable: c["isNullable"].as_bool().unwrap_or(true),
                default,
                uuid: c["isAsUuid"].as_bool().unwrap_or(false),
                generated: c["isGenerated"].as_bool().unwrap_or(false),
                identity: s["identity"]["columnName"] == c["name"],
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let names = |k: &str| -> Vec<String> {
        s[k].as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect()
    };
    Ok(Schema {
        columns,
        primary: names("primaryKey"),
        shard: names("shardKey"),
        ttl_hours: s["ttl"].as_u64().filter(|d| *d > 0).map(|d| d * 24),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_and_alter() {
        let Ddl::Create { name, schema, .. } = parse(
            "CREATE TABLE IF NOT EXISTS users (id INTEGER, region STRING, name STRING NOT NULL DEFAULT 'x', \
             tags ARRAY(STRING), info JSON, PRIMARY KEY(SHARD(region), id)) USING TTL 5 DAYS",
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(name, "users");
        assert_eq!(schema.primary, ["region", "id"]);
        assert_eq!(schema.shard, ["region"]);
        assert_eq!(schema.ttl_hours, Some(120));
        let back = from_json(&schema.to_json()).unwrap();
        assert_eq!(back.columns[3].ty, Ty::Array(Box::new(Ty::String)));
        let row = back.row(&json!({"id": 1, "region": "eu"}), false).unwrap();
        assert_eq!(row["name"], "x");
        assert!(back
            .row(&json!({"id": "x", "region": "eu"}), false)
            .is_err());
        assert!(matches!(
            parse("ALTER TABLE users (ADD age INTEGER, DROP info)"),
            Ok(Ddl::Alter { .. })
        ));
    }
}
