//! Nothing is ever sent: neither the engine nor the code that feeds it can open a connection.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

/// The engine and every facade module that hands it a message.
const SOURCES: &[&str] = &[
    "engines/mail/src",
    "clouds/aws/src/ses.rs",
    "services/aws/ses/src",
    "services/aws/sesv2/src",
    "services/azure/communication/src",
    "services/azure/emaildata/src",
    "services/oci/email/src",
    "services/aws/sns/src/sms.rs",
];

const NETWORK: &[&str] = &[
    "std::net",
    "tokio::net",
    "TcpStream",
    "UdpSocket",
    "hyper",
    "reqwest",
    "Pusher",
    "Command::new",
];

fn files(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_dir() {
        for e in std::fs::read_dir(path).unwrap() {
            files(&e.unwrap().path(), out);
        }
    } else {
        out.push(path.to_path_buf());
    }
}

#[test]
fn mail_code_has_no_way_out() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for source in SOURCES {
        let mut found = Vec::new();
        files(&root.join(source), &mut found);
        assert!(!found.is_empty(), "{source}");
        for file in found {
            let text = std::fs::read_to_string(&file).unwrap();
            for word in NETWORK {
                assert!(!text.contains(word), "{} uses {word}", file.display());
            }
        }
    }
    let manifest = include_str!("../Cargo.toml");
    let deps: Vec<&str> = manifest
        .split("[dependencies]")
        .nth(1)
        .unwrap()
        .split('[')
        .next()
        .unwrap()
        .lines()
        .filter_map(|l| l.split(['.', ' ', '=']).next())
        .filter(|l| !l.is_empty())
        .collect();
    assert_eq!(
        deps,
        ["base64", "mcle-sdk", "serde", "serde_json", "time"],
        "a new dependency of the mail engine must not be able to send"
    );
}
