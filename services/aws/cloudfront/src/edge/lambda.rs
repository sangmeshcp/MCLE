//! Lambda@Edge associations.

use super::config::list;
use super::http::{Failure, Req, Resp};
use super::Exchange;
use serde_json::Value;

fn refuse(behaviour: &Value) -> Result<(), Failure> {
    if list(
        behaviour,
        "LambdaFunctionAssociations",
        "LambdaFunctionAssociation",
    )
    .is_empty()
    {
        return Ok(());
    }
    Err(Failure::new(502, "MCLE: Lambda@Edge is not served."))
}

pub(crate) async fn on_request(
    _x: &Exchange<'_>,
    behaviour: &Value,
    _event_type: &str,
    _req: &mut Req,
    _origin: Option<&mut Value>,
) -> Result<Option<Resp>, Failure> {
    refuse(behaviour)?;
    Ok(None)
}

pub(crate) async fn on_response(
    _x: &Exchange<'_>,
    behaviour: &Value,
    _event_type: &str,
    _req: &Req,
    _resp: &mut Resp,
) -> Result<(), Failure> {
    refuse(behaviour)
}
