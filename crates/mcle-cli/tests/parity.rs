//! `mcle parity check` on the invented recordings, one per cloud and protocol.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../mcle-parity/tests/data")
}

fn check(file: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mcle"))
        .args(["parity", "check"])
        .arg(file)
        // Settings for other instances must not reach the one under check.
        .env("MCLE_SEED_FILE", "/nonexistent")
        .env("MCLE_STATE_DIR", "/nonexistent")
        .output()
        .unwrap()
}

#[test]
fn every_recording_passes() {
    let mut clouds = std::collections::BTreeSet::new();
    for entry in std::fs::read_dir(data()).unwrap() {
        let path = entry.unwrap().path();
        let out = check(&path);
        assert!(
            out.status.success(),
            "{}:\n{}{}",
            path.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        clouds.insert(name.split('-').next().unwrap().to_string());
    }
    assert_eq!(
        clouds.into_iter().collect::<Vec<_>>(),
        ["aws", "azure", "gcp", "ibm", "oci"]
    );
}

/// Recordings of real clouds, `tests/parity/<cloud>/<service>.jsonl`.
#[test]
fn committed_recordings_pass() {
    let parity = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/parity");
    for cloud in ["aws", "azure", "gcp", "oci", "ibm"] {
        let Ok(entries) = std::fs::read_dir(parity.join(cloud)) else {
            continue;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            let out = check(&path);
            assert!(
                out.status.success(),
                "{}:\n{}{}",
                path.display(),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}

#[test]
fn differences_and_unused_allowances_fail() {
    let dir = std::env::temp_dir().join(format!("mcle-parity-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("r.jsonl");
    let sqs = std::fs::read_to_string(data().join("aws-sqs.jsonl")).unwrap();
    let run = |text: String| {
        std::fs::write(&file, text).unwrap();
        check(&file)
    };
    let text = |o: &Output| String::from_utf8_lossy(&o.stdout).into_owned();

    let out = run(sqs.replace(
        "\"VisibilityTimeout\":\"45\"}}}",
        "\"VisibilityTimeout\":\"46\"}}}",
    ));
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out).contains("response.Attributes.VisibilityTimeout"),
        "{}",
        text(&out)
    );

    let allowance = "\"response\":{},\"allow\":[{\"path\":\"response.Nothing\",\"why\":\"x\"}]}";
    let out = run(sqs.replacen("\"response\":{}}", allowance, 1));
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out).contains("is not used"), "{}", text(&out));

    let secret = sqs.replace("hello there", "password=hunter2");
    let out = run(secret);
    assert_eq!(out.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("hunter2"));

    std::fs::remove_file(&file).unwrap();
    std::fs::remove_dir(&dir).unwrap();
}
