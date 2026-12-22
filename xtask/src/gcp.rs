//! The IAM resource name of a Google Cloud REST operation, read from its path.

/// Literals a resource name can start with.
const ROOTS: &[&str] = &[
    "projects",
    "folders",
    "organizations",
    "billingAccounts",
    "policies",
];

/// The `{param}` in a path segment, keeping any `+` out of the template but not the verb.
fn param(segment: &str) -> Option<&str> {
    let inner = segment.split_once('{')?.1.split_once('}')?.0;
    Some(inner.strip_suffix('+').unwrap_or(inner))
}

/// Cloud Storage spells `projects/_/buckets/{b}/objects/{o}` as `/b/{b}/o/{o}`. A copy also
/// reads its source, which one name cannot express, so only the project may grant it.
fn storage(segments: &[&str]) -> Option<String> {
    if segments.iter().any(|s| ["copyTo", "rewriteTo"].contains(s)) {
        return None;
    }
    let at = segments.iter().position(|s| *s == "b")?;
    let bucket = param(segments.get(at + 1)?)?;
    let mut name = format!("projects/_/buckets/{{{bucket}}}");
    if segments.get(at + 2) == Some(&"o") {
        if let Some(object) = segments.get(at + 3).and_then(|s| param(s)) {
            name.push_str(&format!("/objects/{{{object}}}"));
        }
    }
    Some(name)
}

fn name(method: &str, op: &str, path: &str) -> Option<String> {
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.windows(2).any(|w| w == ["storage", "v1"]) {
        return storage(&segments);
    }
    let last = segments.iter().rposition(|s| param(s).is_some())?;
    let first = segments
        .iter()
        .position(|s| ROOTS.contains(s))
        .or_else(|| segments.iter().position(|s| param(s).is_some()))?;
    let mut parts: Vec<String> = segments[first..=last.max(first)]
        .iter()
        .map(|s| match param(s) {
            Some(p) => format!("{{{p}}}"),
            None => s.to_string(),
        })
        .collect();
    // `PUT .../topics/{t}` creates what it names, so the parent is judged.
    let creates = op.ends_with(".create") || op.ends_with(".insert");
    if creates && method == "PUT" && parts.len() > 2 && last == segments.len() - 1 {
        parts.truncate(parts.len() - 2);
    }
    Some(parts.join("/"))
}

pub fn resource(op: &str, method: &str, path: &str) -> String {
    match name(method, op, path) {
        Some(n) => format!("ResourceExtractor::Template({n:?})"),
        None => "ResourceExtractor::Scope".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_paths() {
        let of = |method: &str, path: &str| name(method, "projects.topics.create", path);
        let is = |n: &str| Some(n.to_string());
        assert_eq!(
            of("POST", "/v1/projects/{p}/subscriptions/{s}:pull"),
            is("projects/{p}/subscriptions/{s}")
        );
        assert_eq!(of("PUT", "/v1/projects/{p}/topics/{t}"), is("projects/{p}"));
        assert_eq!(of("GET", "/v1/projects/{p}/topics"), is("projects/{p}"));
        assert_eq!(
            of("GET", "/compute/v1/projects/{p}/global/networks/{n}"),
            is("projects/{p}/global/networks/{n}")
        );
        assert_eq!(
            of("POST", "/upload/storage/v1/b/{b}/o"),
            is("projects/_/buckets/{b}")
        );
        assert_eq!(
            of("POST", "/storage/v1/b/{s}/o/{x}/copyTo/b/{d}/o/{o}"),
            None
        );
        assert_eq!(of("GET", "/storage/v1/b"), None);
        assert_eq!(of("GET", "/v1/{name+}"), is("{name}"));
    }
}
