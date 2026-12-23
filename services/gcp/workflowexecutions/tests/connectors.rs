//! The connector table against the services it names, read from their generated code (a
//! service crate may not depend on another).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_cloud_gcp::flows::CONNECTORS;

#[test]
fn every_connector_is_served() {
    for (connector, method, api, _) in CONNECTORS {
        let op = connector.split_once(".v1.").map(|(_, op)| op).unwrap();
        let dir = format!("{}/../{api}/gen/mod.rs", env!("CARGO_MANIFEST_DIR"));
        let generated = std::fs::read_to_string(dir).unwrap();
        let meta = generated
            .split("OpMeta {")
            .find(|m| m.contains(&format!("name: \"{op}\",")));
        assert!(
            meta.is_some_and(|m| !m.contains("level: FidelityLevel::L0")),
            "{connector} ({method}) is not served"
        );
    }
}
