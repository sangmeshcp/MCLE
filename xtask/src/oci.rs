//! The resource an OCI operation names: every path parameter, outermost first, so that policy
//! evaluation can find the bucket, VCN or stream (and so the compartment) a child belongs to.

fn name(path: &str) -> Option<String> {
    let params: Vec<String> = path
        .split('/')
        .filter(|s| s.starts_with('{'))
        .map(|s| s.replace('+', ""))
        .collect();
    // A namespace on its own holds no compartment; the request's says where a list or create is.
    if params.is_empty() || params == ["{namespaceName}"] {
        return None;
    }
    Some(params.join("/"))
}

pub fn resource(path: &str) -> Option<String> {
    name(path).map(|n| format!("ResourceExtractor::Template({n:?})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_paths() {
        assert_eq!(
            name("/n/{namespaceName}/b/{bucketName}/o/{objectName+}").unwrap(),
            "{namespaceName}/{bucketName}/{objectName}"
        );
        assert_eq!(name("/n/{namespaceName}/b/"), None);
        assert_eq!(name("/20160918/vcns/{vcnId}").unwrap(), "{vcnId}");
    }
}
