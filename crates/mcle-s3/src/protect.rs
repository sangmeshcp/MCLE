//! What keeps a version from being changed or read: object lock and archive storage classes.
//! Facades set these fields on a version's meta; the object operations enforce them.

use crate::err;
use mcle_engine_object::Version;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

/// Sent by a caller that holds `s3:BypassGovernanceRetention`; the facade removes it otherwise.
pub const BYPASS_HEADER: &str = "x-amz-bypass-governance-retention";

pub fn time(v: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(v, &Rfc3339).ok()
}

pub fn bypasses(input: &OpInput) -> bool {
    input
        .header(BYPASS_HEADER)
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

/// Whether the version may not be removed for good at `now`.
pub fn locked(v: &Version, now: OffsetDateTime, bypass: bool) -> bool {
    if v.meta["LegalHold"] == "ON" {
        return true;
    }
    let r = &v.meta["Retention"];
    r["RetainUntilDate"]
        .as_str()
        .and_then(time)
        .is_some_and(|until| until > now && (r["Mode"] == "COMPLIANCE" || !bypass))
}

pub fn locked_error() -> CloudError {
    err(
        ErrorKind::AccessDenied,
        "AccessDenied",
        "Access Denied because object protected by object lock.",
    )
    .with_status(403)
}

pub fn is_archive_class(class: &str) -> bool {
    matches!(class, "GLACIER" | "DEEP_ARCHIVE")
}

/// An archived version with no restored copy at `now`.
pub fn cold(v: &Version, now: OffsetDateTime) -> bool {
    let class = v.meta["StorageClass"].as_str().unwrap_or("STANDARD");
    is_archive_class(class)
        && !v.meta["Restore"]
            .as_str()
            .and_then(time)
            .is_some_and(|expiry| expiry > now)
}

pub fn cold_error() -> CloudError {
    err(
        ErrorKind::AccessDenied,
        "InvalidObjectState",
        "The operation is not valid for the object's storage class",
    )
    .with_status(403)
}
