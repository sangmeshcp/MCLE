//! What the storage data planes and the `storage` control plane share: service properties,
//! stored access policies and where blobs are kept.

use mcle_engine_crud::CrudEngine;
use mcle_engine_object::ObjectEngine;
use mcle_sdk::SandboxId;

const PROPERTY_SECTIONS: [&str; 7] = [
    "Logging",
    "HourMetrics",
    "MinuteMetrics",
    "Cors",
    "DefaultServiceVersion",
    "DeleteRetentionPolicy",
    "StaticWebsite",
];

fn strip_xml_comments(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(i) = rest.find("<!--") {
        out.push_str(&rest[..i]);
        match rest[i..].find("-->") {
            Some(j) => rest = &rest[i + j + 3..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// The XML element for a top-level section, whether written `<T>..</T>` or `<T />`.
fn property_section(xml: &str, tag: &str) -> Option<String> {
    let xml = strip_xml_comments(xml);
    let open = format!("<{tag}");
    let mut from = 0;
    while let Some(i) = xml[from..].find(&open) {
        let start = from + i;
        let rest = &xml[start + open.len()..];
        match rest.chars().next() {
            Some('>' | '/' | ' ' | '\t' | '\r' | '\n') => {
                let close = format!("</{tag}>");
                let head_end = rest.find('>')?;
                if rest[..head_end].ends_with('/') {
                    return Some(xml[start..start + open.len() + head_end + 1].to_string());
                }
                let end = rest.find(&close)? + close.len();
                return Some(xml[start..start + open.len() + end].to_string());
            }
            _ => from = start + open.len(),
        }
    }
    None
}

/// Set replaces only the sections it carries; omitted ones keep their stored value.
pub fn merge_properties(previous: &str, update: &str) -> String {
    let mut out =
        String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?><StorageServiceProperties>");
    for tag in &PROPERTY_SECTIONS {
        if let Some(section) =
            property_section(update, tag).or_else(|| property_section(previous, tag))
        {
            out.push_str(&section);
        }
    }
    out.push_str("</StorageServiceProperties>");
    out
}

/// The object-store bucket holding a blob container's blobs.
pub fn blob_bucket(account: &str, container: &str) -> String {
    format!(
        "azure/{}/{}",
        account.to_ascii_lowercase(),
        container.to_ascii_lowercase()
    )
}

/// Removes the blobs of the containers at or under `id` (a container, an account or a resource
/// group), which would otherwise reappear in a container of the same name. Call it before the
/// containers' records are deleted.
pub fn purge_blobs(engine: &CrudEngine, objects: &ObjectEngine, sb: &SandboxId, id: &str) {
    let id = id.to_ascii_lowercase();
    let mut containers: Vec<String> = engine
        .list_all_with_id_prefix(sb, &format!("{id}/"))
        .into_iter()
        .map(|r| r.id)
        .collect();
    containers.push(id);
    for container in containers {
        let parts: Vec<&str> = container.split('/').collect();
        let [.., "storageaccounts", account, "blobservices", "default", "containers", name] =
            parts[..]
        else {
            continue;
        };
        objects.purge(sb, &blob_bucket(account, name));
        // Blobs stored before the object engine.
        let legacy = format!("blob:{account}/{name}/");
        for r in engine.list(sb, "blob", &legacy) {
            engine.delete(sb, "blob", &r.id);
        }
    }
}

/// Stored access policies an entity may have.
const MAX_POLICIES: usize = 5;

/// The `<SignedIdentifier>` elements of a `Set ACL` body. `None` when there are more than five
/// or an id is missing or longer than 64 characters.
pub fn signed_identifiers(body: &str) -> Option<String> {
    let inner = body
        .split_once("<SignedIdentifiers>")
        .and_then(|(_, rest)| rest.split_once("</SignedIdentifiers>"))
        .map_or("", |(inner, _)| inner);
    let count = inner.matches("<SignedIdentifier>").count();
    let ids: Vec<&str> = inner
        .split("<Id>")
        .skip(1)
        .filter_map(|p| p.split_once("</Id>").map(|(id, _)| id))
        .collect();
    let valid = count <= MAX_POLICIES
        && ids.len() == count
        && ids.iter().all(|id| (1..=64).contains(&id.len()));
    valid.then(|| inner.to_string())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn property_sections_tolerate_whitespace_and_comments() {
        let prev = "<StorageServiceProperties><Cors><CorsRule/></Cors></StorageServiceProperties>";
        let merged = merge_properties(
            prev,
            "<StorageServiceProperties><Cors\n/></StorageServiceProperties>",
        );
        assert!(merged.contains("<Cors\n/>") && !merged.contains("CorsRule"));
        let c = property_section(
            "<StorageServiceProperties><Cors><!-- </Cors> --></Cors></StorageServiceProperties>",
            "Cors",
        )
        .unwrap();
        assert!(c.ends_with("</Cors>") && c.starts_with("<Cors>"));
    }
}
