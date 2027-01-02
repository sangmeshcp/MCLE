//! Glacier's SHA-256 tree hash: hashes of 1 MiB chunks, paired upwards.

use ring::digest::{digest, SHA256};

pub const CHUNK: usize = 1 << 20;

pub fn tree_hash(data: &[u8]) -> String {
    let mut level: Vec<Vec<u8>> = match data.is_empty() {
        true => vec![digest(&SHA256, data).as_ref().to_vec()],
        false => data
            .chunks(CHUNK)
            .map(|c| digest(&SHA256, c).as_ref().to_vec())
            .collect(),
    };
    while level.len() > 1 {
        level = level
            .chunks(2)
            .map(|pair| match pair {
                [a, b] => digest(&SHA256, &[a.as_slice(), b].concat())
                    .as_ref()
                    .to_vec(),
                _ => pair[0].clone(),
            })
            .collect();
    }
    level[0].iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_chunk_is_a_plain_hash_and_two_are_paired() {
        assert_eq!(
            tree_hash(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let data = vec![7u8; CHUNK + 1];
        let leaves = [
            digest(&SHA256, &data[..CHUNK]).as_ref().to_vec(),
            digest(&SHA256, &data[CHUNK..]).as_ref().to_vec(),
        ]
        .concat();
        let root: String = digest(&SHA256, &leaves)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(tree_hash(&data), root);
    }
}
