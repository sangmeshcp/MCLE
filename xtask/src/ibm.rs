//! The resource an IBM Cloud operation names, where its path says which instance or project it
//! is in: policies scope by it, and the last id alone does not say.

const CONTAINERS: &[&str] = &["instances", "projects", "deployments"];

fn name(path: &str) -> Option<String> {
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let first = segments
        .windows(2)
        .position(|w| CONTAINERS.contains(&w[0]) && w[1].starts_with('{'))?;
    let last = segments.iter().rposition(|s| s.starts_with('{'))?;
    Some(segments[first..=last].join("/"))
}

pub fn resource(path: &str) -> Option<String> {
    name(path).map(|n| format!("ResourceExtractor::Template({n:?})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_paths() {
        let is = |n: &str| Some(n.to_string());
        assert_eq!(
            name("/a/v1/instances/{guid}/environments/{id}/toggle"),
            is("instances/{guid}/environments/{id}")
        );
        assert_eq!(name("/v2/projects/{id}"), is("projects/{id}"));
        assert_eq!(name("/v2/resource_instances/{id}"), None);
    }
}
