//! Requests that need more than one permission: copies, transactions, re-encryption, and handing
//! a role to a service (`iam:PassRole`). Manifests put what the one resource string cannot hold
//! in it: `passing <service> <role>… for <resource>`, or `<source key> to <key>`.

/// One permission a request needs.
pub struct Need {
    pub action: String,
    pub resource: Option<String>,
    /// The `iam:PassedToService` value, for `iam:PassRole`.
    pub passed_to: Option<String>,
    /// Only an explicit deny of it matters.
    pub deny_only: bool,
}

fn need(action: &str, resource: Option<&str>) -> Need {
    Need {
        action: action.to_string(),
        resource: resource.map(str::to_string),
        passed_to: None,
        deny_only: false,
    }
}

/// Actions whose manifest resource may hand over a role. Anything else is taken literally, so a
/// name that merely looks like one changes nothing.
fn passes_roles(action: &str) -> bool {
    matches!(
        action,
        "apigateway:POST"
            | "apigateway:PUT"
            | "apigateway:PATCH"
            | "appconfig:CreateConfigurationProfile"
            | "appconfig:UpdateConfigurationProfile"
            | "application-autoscaling:RegisterScalableTarget"
            | "autoscaling:CreateAutoScalingGroup"
            | "autoscaling:PutLifecycleHook"
            | "autoscaling:UpdateAutoScalingGroup"
            | "cloudformation:ContinueUpdateRollback"
            | "cloudformation:CreateChangeSet"
            | "cloudformation:CreateStack"
            | "cloudformation:DeleteStack"
            | "cloudformation:UpdateStack"
            | "dax:CreateCluster"
            | "ecs:RegisterTaskDefinition"
            | "eks:CreateAddon"
            | "eks:CreateCluster"
            | "eks:CreateFargateProfile"
            | "eks:CreateNodegroup"
            | "eks:CreatePodIdentityAssociation"
            | "eks:UpdateAddon"
            | "eks:UpdatePodIdentityAssociation"
            | "events:PutRule"
            | "lambda:CreateFunction"
            | "lambda:UpdateFunctionConfiguration"
            | "logs:PutDeliveryDestination"
            | "logs:PutSubscriptionFilter"
            | "rds:CreateDBCluster"
            | "rds:CreateDBInstance"
            | "rds:CreateDBInstanceReadReplica"
            | "rds:ModifyDBCluster"
            | "rds:ModifyDBInstance"
            | "states:CreateStateMachine"
            | "states:UpdateStateMachine"
    )
}

/// The service, the roles and the resource of a `passing … for …` string.
fn split<'a>(action: &str, resource: &'a str) -> Option<(&'a str, &'a str, &'a str)> {
    let rest = resource
        .strip_prefix("passing ")
        .filter(|_| passes_roles(action))?;
    // At the last one: a role cannot hold spaces, so a name containing " for " shows up as one.
    let (head, base) = rest.rsplit_once(" for ")?;
    let (service, roles) = head.split_once(' ')?;
    Some((service, roles, base))
}

/// The operation's own resource within `resource`.
pub fn base<'a>(action: &str, resource: &'a str) -> &'a str {
    split(action, resource).map_or(resource, |(_, _, base)| base)
}

/// What `action` on `resource` needs, when it is not just that.
pub fn needs(action: &str, resource: Option<&str>) -> Option<Vec<Need>> {
    let named = resource.unwrap_or_default();
    if let Some((service, roles, base)) = split(action, named) {
        let mut out = vec![need(action, Some(base).filter(|b| !b.is_empty()))];
        // `*` is a role not sent; `…:user/*` is API Gateway passing on the caller's own identity.
        for role in roles.split_whitespace() {
            if role == "*" || role == "arn:aws:iam::*:user/*" {
                continue;
            }
            out.push(Need {
                passed_to: Some(service.to_string()),
                // Something that is no ARN could be any role.
                ..need(
                    "iam:PassRole",
                    Some(if role.starts_with("arn:") {
                        role
                    } else {
                        "role/*"
                    }),
                )
            });
        }
        return Some(out);
    }
    Some(match action {
        // The source is named in a header the evaluator does not see.
        "s3:CopyObject" | "s3:UploadPartCopy" => {
            vec![
                need("s3:PutObject", resource),
                need("s3:GetObject", Some("*")),
            ]
        }
        "dynamodb:TransactGetItems" => vec![need("dynamodb:GetItem", resource)],
        "dynamodb:TransactWriteItems" => vec![
            need("dynamodb:PutItem", resource),
            need("dynamodb:UpdateItem", resource),
            need("dynamodb:DeleteItem", resource),
            Need {
                deny_only: true,
                ..need("dynamodb:ConditionCheckItem", resource)
            },
        ],
        "kms:ReEncrypt" => {
            let (from, to) = named.split_once(" to ").unwrap_or(("*", named));
            vec![
                need("kms:ReEncryptFrom", Some(from)),
                need("kms:ReEncryptTo", Some(to)),
            ]
        }
        _ => return None,
    })
}
