//! The resource an Azure operation is judged on: role assignments scope by ARM ID, which the
//! management path spells out, and data planes by account host and the path inside it.

/// `/subscriptions/{s}/…/providers/Ns/type/{name}` up to the last resource the path names;
/// an action (`listKeys`) or a collection after it is not part of the ID.
fn arm(path: &str) -> Option<String> {
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let first = *segments.first()?;
    let rooted = ["subscriptions", "providers"]
        .iter()
        .any(|r| first.eq_ignore_ascii_case(r));
    let scoped = first.starts_with('{') && segments.contains(&"providers");
    if !(rooted || scoped) {
        return None;
    }
    let provider = segments.iter().rposition(|s| *s == "providers");
    let keep = match provider {
        Some(at) => {
            let pairs = segments.len().saturating_sub(at + 2) / 2;
            match pairs {
                0 => at,
                n => at + 2 + n * 2,
            }
        }
        None => segments.len() / 2 * 2,
    };
    if keep == 0 {
        return None;
    }
    Some(format!("/{}", segments[..keep].join("/").replace('+', "")))
}

fn data(service: &str, path: &str) -> Option<String> {
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let param = |i: usize| {
        segments
            .get(i)
            .filter(|s| s.starts_with('{'))
            .map(|s| s.replace('+', ""))
    };
    let under = |prefix: &str, i: usize| match param(i) {
        Some(p) => format!("{{host}}/{prefix}{p}"),
        None => "{host}".into(),
    };
    Some(match service {
        "queue" => under("", 0),
        "tables" => match segments.first() {
            Some(s) if s.starts_with('{') => format!("{{host}}/{}", s.split('(').next()?),
            _ => "{host}".into(),
        },
        "keyvaultdata" => match segments.first() {
            Some(&kind @ ("keys" | "secrets" | "certificates")) => under(&format!("{kind}/"), 1),
            _ => "{host}".into(),
        },
        "cosmosdata" => match (param(1), param(3)) {
            (Some(db), Some(c)) if segments.get(2) == Some(&"colls") => {
                format!("{{host}}/dbs/{db}/colls/{c}")
            }
            (Some(db), _) => format!("{{host}}/dbs/{db}"),
            _ => "{host}".into(),
        },
        "appconfigdata" | "eventgriddata" => "{host}".into(),
        _ => return None,
    })
}

pub fn resource(service: &str, path: &str) -> Option<String> {
    data(service, path)
        .or_else(|| arm(path))
        .map(|n| format!("ResourceExtractor::Template({n:?})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_paths() {
        let v = "/subscriptions/{s}/resourceGroups/{g}/providers/Microsoft.KeyVault/vaults";
        assert_eq!(arm(&format!("{v}/{{n}}")).unwrap(), format!("{v}/{{n}}"));
        assert_eq!(
            arm(&format!("{v}/{{n}}/listKeys")).unwrap(),
            format!("{v}/{{n}}")
        );
        assert_eq!(
            arm(v).unwrap(),
            "/subscriptions/{s}/resourceGroups/{g}",
            "a collection is judged on its parent"
        );
        assert_eq!(
            arm("/{scope+}/providers/Microsoft.Authorization/roleAssignments/{id}").unwrap(),
            "/{scope}/providers/Microsoft.Authorization/roleAssignments/{id}"
        );
        assert_eq!(arm("/metadata/endpoints"), None);
        assert_eq!(
            data("keyvaultdata", "/secrets/{secret-name}/{version}").unwrap(),
            "{host}/secrets/{secret-name}"
        );
        assert_eq!(
            data("queue", "/{queueName}/messages").unwrap(),
            "{host}/{queueName}"
        );
    }
}
