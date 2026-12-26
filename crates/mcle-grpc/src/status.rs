use mcle_sdk::error::ErrorKind;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Code {
    Ok = 0,
    Cancelled = 1,
    Unknown = 2,
    InvalidArgument = 3,
    DeadlineExceeded = 4,
    NotFound = 5,
    AlreadyExists = 6,
    PermissionDenied = 7,
    ResourceExhausted = 8,
    FailedPrecondition = 9,
    Aborted = 10,
    OutOfRange = 11,
    Unimplemented = 12,
    Internal = 13,
    Unavailable = 14,
    DataLoss = 15,
    Unauthenticated = 16,
}

const NAMES: [(&str, Code); 17] = [
    ("OK", Code::Ok),
    ("CANCELLED", Code::Cancelled),
    ("UNKNOWN", Code::Unknown),
    ("INVALID_ARGUMENT", Code::InvalidArgument),
    ("DEADLINE_EXCEEDED", Code::DeadlineExceeded),
    ("NOT_FOUND", Code::NotFound),
    ("ALREADY_EXISTS", Code::AlreadyExists),
    ("PERMISSION_DENIED", Code::PermissionDenied),
    ("RESOURCE_EXHAUSTED", Code::ResourceExhausted),
    ("FAILED_PRECONDITION", Code::FailedPrecondition),
    ("ABORTED", Code::Aborted),
    ("OUT_OF_RANGE", Code::OutOfRange),
    ("UNIMPLEMENTED", Code::Unimplemented),
    ("INTERNAL", Code::Internal),
    ("UNAVAILABLE", Code::Unavailable),
    ("DATA_LOSS", Code::DataLoss),
    ("UNAUTHENTICATED", Code::Unauthenticated),
];

impl Code {
    pub fn from_name(name: &str) -> Option<Code> {
        NAMES.iter().find(|(n, _)| *n == name).map(|(_, c)| *c)
    }

    pub fn from_number(n: u8) -> Option<Code> {
        NAMES.get(usize::from(n)).map(|(_, c)| *c)
    }

    pub fn name(self) -> &'static str {
        NAMES[self as usize].0
    }

    fn from_error(kind: ErrorKind, http_status: u16) -> Code {
        match (http_status, kind) {
            (501, _) => Code::Unimplemented,
            (503, _) => Code::Unavailable,
            (504, _) => Code::DeadlineExceeded,
            (_, ErrorKind::InvalidArgument) => Code::InvalidArgument,
            (_, ErrorKind::NotFound) => Code::NotFound,
            (_, ErrorKind::AlreadyExists) => Code::AlreadyExists,
            (_, ErrorKind::Conflict) => Code::Aborted,
            (_, ErrorKind::Unauthenticated) => Code::Unauthenticated,
            (_, ErrorKind::AccessDenied) => Code::PermissionDenied,
            (_, ErrorKind::Throttled) => Code::ResourceExhausted,
            (_, ErrorKind::NotImplemented) => Code::Unimplemented,
            (_, ErrorKind::Internal) => Code::Internal,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub code: Code,
    pub message: String,
    /// `google.rpc` error details in their JSON `Any` form (with `@type`).
    pub details: Vec<Value>,
}

impl Status {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Status {
            code,
            message: message.into(),
            details: Vec::new(),
        }
    }

    /// The status for an error, taking message, canonical name and details from the adapter's
    /// rendering of it where that is a `google.rpc.Status` envelope, so REST and gRPC agree.
    pub fn from_error(err: &mcle_sdk::CloudError, rendered: &Value) -> Self {
        let envelope = &rendered["error"];
        let code = envelope["status"]
            .as_str()
            .and_then(Code::from_name)
            .filter(|c| *c != Code::Ok)
            .unwrap_or_else(|| Code::from_error(err.kind, err.http_status));
        Status {
            code,
            message: envelope["message"]
                .as_str()
                .unwrap_or(&err.message)
                .to_string(),
            details: envelope["details"].as_array().cloned().unwrap_or_default(),
        }
    }

    /// The status a server sent in `headers` (its trailers, or a trailers-only response), and
    /// the serialized `google.rpc.Status` of its details. `None` without `grpc-status`.
    pub fn from_wire(headers: &http::HeaderMap) -> Option<(Status, Option<Vec<u8>>)> {
        use base64::Engine as _;
        let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
        let code = text("grpc-status")?;
        let code = code
            .parse()
            .ok()
            .and_then(Code::from_number)
            .unwrap_or(Code::Unknown);
        let message = mcle_sdk::util::percent_decode(text("grpc-message").unwrap_or_default());
        let details = text("grpc-status-details-bin").and_then(|v| {
            base64::engine::general_purpose::STANDARD_NO_PAD
                .decode(v.trim_end_matches('='))
                .ok()
        });
        Some((Status::new(code, message), details))
    }

    /// `grpc-message` is percent-encoded UTF-8.
    pub(crate) fn encoded_message(&self) -> String {
        self.message
            .bytes()
            .map(|b| match b {
                b' '..=b'~' if b != b'%' => char::from(b).to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect()
    }
}
