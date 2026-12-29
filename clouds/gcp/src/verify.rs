//! Refuses a JWT that names the emulator's own Google signing key but was not signed by it
//! (`MCLE_VERIFY_SIGNATURES=1`). Every other credential is accepted as without the setting.

use crate::tokens;
use mcle_identity::verify;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, CloudId, Host, OpInput, OpMeta, PipelineLayer, RequestContext};
use std::sync::Arc;

pub fn signature_layer(_host: &Host) -> Option<Arc<dyn PipelineLayer>> {
    verify::enabled().then(|| Arc::new(TokenCheck) as _)
}

struct TokenCheck;

#[async_trait::async_trait]
impl PipelineLayer for TokenCheck {
    fn name(&self) -> &'static str {
        "gcp-signatures"
    }

    async fn before(
        &self,
        ctx: &RequestContext,
        _meta: &OpMeta,
        input: &OpInput,
    ) -> Result<(), CloudError> {
        let token = input
            .header("authorization")
            .and_then(mcle_identity::bearer);
        match token {
            Some(t) if ctx.cloud == CloudId::GCP && !tokens::accepts(t) => Err(CloudError::new(
                ErrorKind::Unauthenticated,
                "Request had invalid authentication credentials. Expected OAuth 2 access token, \
                 login cookie or other valid authentication credential.",
            )),
            _ => Ok(()),
        }
    }
}
