//! An internal "notes" API, emulated by a crate that MCLE does not know about.
#![forbid(unsafe_code)]

use mcle_sdk::{
    CloudError, CloudId, FidelityLevel, Host, IamAction, Idempotency, LroBehavior, OpId, OpInput,
    OpMeta, OpOutput, Plane, RequestContext, ResourceExtractor, Route, RouteMatch, RouteTable,
    ServiceFacade, ServiceManifest, Store, Tier,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

static MANIFEST: ServiceManifest = ServiceManifest {
    cloud: CloudId::AWS,
    name: "acme-notes",
    display: "Acme Notes",
    tier: Tier::T2,
    engines: &[],
    protocol: "restJson1",
    // The SigV4 service name: it keeps requests for this service apart from AWS's own.
    signing_name: "acme-notes",
};

const fn op(
    name: &'static str,
    action: &'static str,
    resource: ResourceExtractor,
    plane: Plane,
) -> OpMeta {
    OpMeta {
        name,
        iam_action: IamAction(action),
        resource,
        level: FidelityLevel::L1,
        lro: LroBehavior::None,
        emits: &[],
        idempotency: Idempotency::None,
        plane,
        crud: None,
        permissions: &[],
    }
}

const NAME: ResourceExtractor = ResourceExtractor::PathParam("name");

static OPS: [OpMeta; 5] = [
    op(
        "CreateNote",
        "acme-notes:CreateNote",
        ResourceExtractor::BodyField("name"),
        Plane::Control,
    ),
    op("GetNote", "acme-notes:GetNote", NAME, Plane::Data),
    op("UpdateNote", "acme-notes:UpdateNote", NAME, Plane::Data),
    op("DeleteNote", "acme-notes:DeleteNote", NAME, Plane::Control),
    op(
        "ListNotes",
        "acme-notes:ListNotes",
        ResourceExtractor::Scope,
        Plane::Data,
    ),
];

const fn route(op: u16, method: &'static str, path: &'static str) -> Route {
    Route {
        op: OpId(op),
        matcher: RouteMatch::Rest {
            method,
            path,
            query: &[],
        },
    }
}

static ROUTES: RouteTable = RouteTable {
    case_insensitive: false,
    routes: &[
        route(0, "POST", "/notes"),
        route(1, "GET", "/notes/{name}"),
        route(2, "PUT", "/notes/{name}"),
        route(3, "DELETE", "/notes/{name}"),
        route(4, "GET", "/notes"),
    ],
};

#[derive(Serialize, Deserialize)]
struct Note {
    name: String,
    text: String,
}

pub struct AcmeNotes {
    notes: Store<Note>,
}

impl AcmeNotes {
    pub fn new(host: &Host) -> Self {
        // State kept in the host's store is reset, sandboxed and snapshotted like MCLE's own.
        AcmeNotes {
            notes: Store::new(host.state.clone(), "ext.acme-notes"),
        }
    }
}

fn missing(name: &str) -> CloudError {
    CloudError::not_found(format!("no note named {name}")).with_code("NoteNotFound")
}

#[async_trait::async_trait]
impl ServiceFacade for AcmeNotes {
    fn manifest(&self) -> &'static ServiceManifest {
        &MANIFEST
    }

    fn routes(&self) -> &'static RouteTable {
        &ROUTES
    }

    fn ops(&self) -> &'static [OpMeta] {
        &OPS
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sandbox = &ctx.sandbox;
        let name = input.param("name").unwrap_or_default();
        let text = input.body_str("text").unwrap_or_default().to_string();
        match self.op_meta(op).name {
            "CreateNote" => {
                let name = input
                    .body_str("name")
                    .filter(|n| !n.is_empty())
                    .ok_or_else(|| CloudError::invalid("name is required"))?;
                let note = Note {
                    name: name.to_string(),
                    text,
                };
                if !self.notes.insert_new(sandbox, name, &note)? {
                    return Err(CloudError::already_exists(format!("{name} exists"))
                        .with_code("NoteExists"));
                }
                Ok(OpOutput::json_status(201, json!(note)))
            }
            "GetNote" => {
                let note = self.notes.get(sandbox, name).ok_or_else(|| missing(name))?;
                Ok(OpOutput::json(json!(note)))
            }
            "UpdateNote" => {
                self.notes.get(sandbox, name).ok_or_else(|| missing(name))?;
                let note = Note {
                    name: name.to_string(),
                    text,
                };
                self.notes.put(sandbox, name, &note)?;
                Ok(OpOutput::json(json!(note)))
            }
            "DeleteNote" => {
                self.notes
                    .delete(sandbox, name)
                    .ok_or_else(|| missing(name))?;
                Ok(OpOutput::empty(204))
            }
            "ListNotes" => {
                let notes: Vec<Note> = self
                    .notes
                    .list(sandbox, "")
                    .into_iter()
                    .map(|(_, note)| note)
                    .collect();
                Ok(OpOutput::json(json!({ "notes": notes })))
            }
            other => Err(CloudError::not_implemented(&ctx.service, other)),
        }
    }
}
