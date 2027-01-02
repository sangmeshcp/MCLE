//! Git's object ids, so that the ids here are the ones git itself would give.

use ring::digest::{digest, SHA1_FOR_LEGACY_USE_ONLY};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub blob: String,
    /// `NORMAL`, `EXECUTABLE` or `SYMLINK`.
    pub mode: String,
}

/// A commit's files by path; folders are implied.
pub type Files = BTreeMap<String, Entry>;

pub fn mode_bits(mode: &str) -> &'static str {
    match mode {
        "EXECUTABLE" => "100755",
        "SYMLINK" => "120000",
        _ => "100644",
    }
}

fn raw_id(kind: &str, data: &[u8]) -> Vec<u8> {
    let mut object = format!("{kind} {}\0", data.len()).into_bytes();
    object.extend_from_slice(data);
    digest(&SHA1_FOR_LEGACY_USE_ONLY, &object).as_ref().to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn object_id(kind: &str, data: &[u8]) -> String {
    hex(&raw_id(kind, data))
}

/// The id of the tree under `prefix`, which is empty or ends in `/`.
pub fn tree_id(files: &Files, prefix: &str) -> String {
    hex(&raw_tree(files, prefix))
}

fn raw_tree(files: &Files, prefix: &str) -> Vec<u8> {
    // Git orders a folder as if its name ended in `/`.
    let mut entries: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for (path, entry) in files.range(prefix.to_string()..) {
        let Some(rest) = path.strip_prefix(prefix) else {
            break;
        };
        match rest.split_once('/') {
            Some((folder, _)) => {
                entries.entry(format!("{folder}/")).or_insert_with(|| {
                    let below = raw_tree(files, &format!("{prefix}{folder}/"));
                    let mut e = format!("40000 {folder}\0").into_bytes();
                    e.extend(below);
                    e
                });
            }
            None => {
                let mut e = format!("{} {rest}\0", mode_bits(&entry.mode)).into_bytes();
                let blob = &entry.blob;
                e.extend(
                    (0..blob.len() / 2)
                        .filter_map(|i| u8::from_str_radix(&blob[i * 2..i * 2 + 2], 16).ok()),
                );
                entries.insert(rest.to_string(), e);
            }
        }
    }
    let data: Vec<u8> = entries.into_values().flatten().collect();
    raw_id("tree", &data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_gits() {
        // `echo hello | git hash-object --stdin` and the tree holding it as `a/b.txt`.
        let blob = object_id("blob", b"hello\n");
        assert_eq!(blob, "ce013625030ba8dba906f756967f9e9ca394464a");
        let empty = Files::new();
        assert_eq!(
            tree_id(&empty, ""),
            "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
        );
        // `a.txt` sorts before the folder `a`.
        let file = Entry {
            blob,
            mode: "NORMAL".into(),
        };
        let two = Files::from([("a.txt".into(), file.clone()), ("a/b.txt".into(), file)]);
        assert_eq!(
            tree_id(&two, ""),
            "e9d00327ba627626531609529f87f79a0b097ba5"
        );
    }
}
