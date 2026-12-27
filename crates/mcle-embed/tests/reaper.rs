//! A starting instance removes what a killed one left, using a stand-in container CLI.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used)]

use std::os::unix::fs::PermissionsExt;

#[test]
fn starting_removes_a_dead_owners_containers_and_no_others() {
    let dir = std::env::temp_dir().join(format!("mcle-embed-reap-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (cli, log) = (dir.join("docker"), dir.join("log"));
    let script = format!(
        "#!/bin/sh\necho \"$@\" >> {}\n[ \"$1\" = ps ] && printf 'dead1 999999999\\nlive1 {}\\nfar1 999999999 other/pid:[1]\\n'\nexit 0\n",
        log.display(),
        std::process::id()
    );
    std::fs::write(&cli, script).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    // The only test in this binary, so no other thread reads the environment.
    std::env::set_var("MCLE_SIDECARS", &cli);
    drop(mcle_embed::Mcle::start().unwrap());
    let calls = std::fs::read_to_string(&log).unwrap();
    let removed: Vec<&str> = calls.lines().filter(|l| l.starts_with("rm ")).collect();
    assert!(!removed.is_empty(), "{calls}");
    assert!(removed.iter().all(|l| *l == "rm -f -v dead1"), "{calls}");
    let _ = std::fs::remove_dir_all(&dir);
}
