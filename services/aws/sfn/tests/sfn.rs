//! The `aws-sdk:` table against the services it names, read from their generated code (a
//! service crate may not depend on another).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_svc_aws_sfn::SERVICES;

#[test]
fn every_listed_operation_is_served() {
    for s in SERVICES {
        let path = format!("{}/../{}/gen/mod.rs", env!("CARGO_MANIFEST_DIR"), s.service);
        let generated = std::fs::read_to_string(&path).unwrap();
        for name in s.ops {
            let meta = generated
                .split("OpMeta {")
                .find(|m| m.contains(&format!("name: \"{name}\",")));
            assert!(
                meta.is_some_and(|m| !m.contains("level: FidelityLevel::L0")),
                "{}.{name} is not served",
                s.service
            );
        }
    }
}
