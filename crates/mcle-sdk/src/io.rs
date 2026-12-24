use bytes::Bytes;
use serde_json::Value;

#[derive(Clone, Debug, Default)]
pub struct RequestHead {
    pub method: String,
    pub path: String,
    pub query: String,
    pub host: String,
    pub headers: Vec<(String, String)>,
}

impl RequestHead {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Clone, Debug, Default)]
pub struct OpInput {
    pub method: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub path_params: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Value,
    pub raw: Bytes,
}

impl OpInput {
    pub fn param(&self, name: &str) -> Option<&str> {
        self.path_params
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
    pub fn query(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
    pub fn body_str(&self, field: &str) -> Option<&str> {
        self.body.get(field).and_then(Value::as_str)
    }
    pub fn lookup(&self, name: &str) -> Option<String> {
        self.param(name)
            .or_else(|| self.query(name))
            .map(str::to_string)
            .or_else(|| self.body_str(name).map(str::to_string))
    }

    /// Every value at `path`, with `[]` and `{}` fanned out. `None` in the list stands for a
    /// value that is there but is not a string.
    ///
    /// A plain name is the path parameter, or else both the query and the body value: services
    /// differ in which they read, so a permission is checked on each.
    pub fn lookup_all(&self, path: &str) -> Vec<Option<String>> {
        let plain = !path.contains(['.', '[', '{']);
        let mut out = Vec::new();
        if plain {
            if let Some(v) = self.param(path) {
                return vec![Some(v.to_string())];
            }
            out.extend(self.query(path).map(|v| Some(v.to_string())));
        } else {
            // A query-protocol request may carry the same structure as `name.member.1.x`.
            let first = path.split(['.', '[', '{']).next().unwrap_or_default();
            let flattened = |k: &String| {
                k.strip_prefix(first)
                    .is_some_and(|rest| rest.starts_with('.'))
            };
            if self.query.iter().any(|(k, _)| flattened(k)) {
                out.push(None);
            }
        }
        for found in walk(&self.body, path) {
            let value = match found {
                Found::Value(Value::String(s)) => Some(s.clone()),
                Found::Key(k) => Some(k.to_string()),
                _ => None,
            };
            if !plain || !out.contains(&value) {
                out.push(value);
            }
        }
        out
    }
}

/// What a path leads to in a body.
#[derive(Clone, Copy, Debug)]
pub enum Found<'a> {
    Value(&'a Value),
    Key(&'a str),
    /// Something is there, but not of the shape the path expects.
    Other,
}

/// The values at `path` under `root`. Segments are separated by `.`; `name[]` steps into every
/// element of a list, `name{}` into every value of an object, or yields its keys when nothing
/// follows. Absent and `null` members yield nothing. The work is bounded by the size of `root`
/// and no recursion follows its depth.
#[doc(hidden)]
pub fn walk<'a>(root: &'a Value, path: &str) -> Vec<Found<'a>> {
    let mut nodes = vec![Found::Value(root)];
    let mut segments = path.split('.').peekable();
    while let Some(segment) = segments.next() {
        let name_end = segment.find(['[', '{']).unwrap_or(segment.len());
        let (name, markers) = segment.split_at(name_end);
        if !name.is_empty() {
            nodes = nodes
                .into_iter()
                .filter_map(|n| match n {
                    Found::Value(Value::Object(o)) => {
                        o.get(name).filter(|v| !v.is_null()).map(Found::Value)
                    }
                    Found::Value(Value::Null) => None,
                    _ => Some(Found::Other),
                })
                .collect();
        }
        let last_segment = segments.peek().is_none();
        let mut markers = markers;
        while !markers.is_empty() {
            let list = markers.starts_with("[]");
            markers = markers.get(2..).unwrap_or_default();
            let keys = !list && markers.is_empty() && last_segment;
            let mut next = Vec::new();
            for n in nodes {
                match n {
                    Found::Value(Value::Array(a)) if list => {
                        next.extend(a.iter().map(Found::Value));
                    }
                    Found::Value(Value::Object(o)) if !list && keys => {
                        next.extend(o.keys().map(|k| Found::Key(k)));
                    }
                    Found::Value(Value::Object(o)) if !list => {
                        next.extend(o.values().map(Found::Value));
                    }
                    _ => next.push(Found::Other),
                }
            }
            nodes = next;
        }
    }
    nodes.retain(|n| !matches!(n, Found::Value(Value::Null)));
    nodes
}

#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    Empty,
    Json(Value),
    Text { content_type: String, data: String },
    Bytes { content_type: String, data: Bytes },
}

#[derive(Clone, Debug, PartialEq)]
pub struct OpOutput {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Body,
}

impl OpOutput {
    pub fn json(value: Value) -> Self {
        Self::json_status(200, value)
    }
    pub fn json_status(status: u16, value: Value) -> Self {
        OpOutput {
            status,
            headers: Vec::new(),
            body: Body::Json(value),
        }
    }
    pub fn empty(status: u16) -> Self {
        OpOutput {
            status,
            headers: Vec::new(),
            body: Body::Empty,
        }
    }
    pub fn with_header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn input(body: Value) -> OpInput {
        OpInput {
            body,
            ..OpInput::default()
        }
    }

    #[test]
    fn paths_fan_out_and_flag_wrong_shapes() {
        let i = input(json!({
            "a": [{"b": "1"}, {"b": 2}, {"c": "3"}, {"b": null}],
            "m": {"t1": [], "t2": {"b": "x"}},
            "s": "text",
        }));
        let all = |p| i.lookup_all(p);
        assert_eq!(all("a[].b"), vec![Some("1".into()), None]);
        assert_eq!(all("m{}"), vec![Some("t1".into()), Some("t2".into())]);
        assert_eq!(all("m{}.b"), vec![None, Some("x".into())]);
        assert_eq!(all("s[].b"), vec![None]);
        assert_eq!(all("s.b"), vec![None]);
        assert_eq!(all("a"), vec![None]);
        assert!(all("missing.b").is_empty() && all("missing").is_empty());
        assert!(input(Value::Null).lookup_all("a.b").is_empty());
    }

    #[test]
    fn query_and_body_are_both_reported() {
        let mut i = input(json!({"Role": "body", "Targets": []}));
        i.query = vec![
            ("Role".into(), "query".into()),
            ("Targets.member.1.RoleArn".into(), "r".into()),
        ];
        assert_eq!(
            i.lookup_all("Role"),
            vec![Some("query".into()), Some("body".into())]
        );
        assert_eq!(i.lookup_all("Targets[].RoleArn"), vec![None]);
    }
}
