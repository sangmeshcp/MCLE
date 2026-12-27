//! Topic operations that differ from plain record storage.

use crate::publish::{attributes, invalid, tag_list};
use crate::Sns;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext, Scope};
use serde_json::{json, Value};

const PAGE: usize = 100;

fn valid_name(name: &str, fifo: bool) -> bool {
    let stem = if fifo {
        match name.strip_suffix(".fifo") {
            Some(stem) => stem,
            None => return false,
        }
    } else {
        name
    };
    !stem.is_empty()
        && name.len() <= 256
        && stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn parent(ctx: &RequestContext) -> String {
    match &ctx.scope {
        Scope::Aws { account, region } => format!("{account}/{region}"),
        _ => "000000000000/us-east-1".into(),
    }
}

impl Sns {
    /// The answer to a topic operation that the stored record alone does not give, or `None`
    /// to serve it as record storage, after bringing the record up to date.
    pub(crate) fn topic_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Option<OpOutput>, CloudError> {
        let out = match op {
            "CreateTopic" => {
                let name = input.body_str("Name").unwrap_or_default();
                let wanted = attributes(&input.body["Attributes"]);
                let fifo = wanted.get("FifoTopic").is_some_and(|v| v == "true");
                if !valid_name(name, fifo) {
                    return Err(invalid("Invalid parameter: Topic Name"));
                }
                let id = format!("{}/{name}", parent(ctx));
                let Some(rec) = self.generic.engine().get(&ctx.sandbox, "topic", &id) else {
                    return Ok(None);
                };
                // Creating a topic again is idempotent, unless it would change it.
                if wanted
                    .iter()
                    .any(|(k, v)| rec.body["Attributes"].get(k) != Some(v))
                {
                    return Err(invalid(
                        "Invalid parameter: Attributes Reason: Topic already exists with different attributes",
                    ));
                }
                let tags = tag_list(&input.body["Tags"]);
                if !tags.is_empty() && tags != tag_list(&rec.body["Tags"]) {
                    return Err(invalid(
                        "Invalid parameter: Tags Reason: Topic already exists with different tags",
                    ));
                }
                json!({ "TopicArn": rec.body["TopicArn"] })
            }
            "DeleteTopic" => {
                let arn = input.body_str("TopicArn").unwrap_or_default();
                if self.topic(ctx, arn).is_ok() {
                    return Ok(None);
                }
                if !arn.starts_with("arn:") {
                    return Err(invalid("Invalid parameter: TopicArn"));
                }
                json!({})
            }
            "ListTopics" => {
                let mut topics: Vec<(String, Value)> = self
                    .generic
                    .engine()
                    .list(&ctx.sandbox, "topic", &parent(ctx))
                    .into_iter()
                    .map(|r| (r.name, r.body["TopicArn"].clone()))
                    .collect();
                topics.sort_by(|a, b| a.0.cmp(&b.0));
                let after = input.body_str("NextToken");
                let mut page: Vec<_> = topics
                    .into_iter()
                    .filter(|(name, _)| after.is_none_or(|a| name.as_str() > a))
                    .collect();
                let more = page.len() > PAGE;
                page.truncate(PAGE);
                let next = page.last().map(|(name, _)| name.clone()).filter(|_| more);
                let mut out = json!({
                    "Topics": page.iter().map(|(_, arn)| json!({"TopicArn": arn})).collect::<Vec<_>>(),
                });
                if let Some(next) = next {
                    out["NextToken"] = json!(next);
                }
                out
            }
            "GetTopicAttributes" => {
                let arn = input.body_str("TopicArn").unwrap_or_default();
                let Ok(rec) = self.topic(ctx, arn) else {
                    return Ok(None);
                };
                let (mut confirmed, mut pending) = (0, 0);
                for s in self.subscriptions(ctx) {
                    if s.body["TopicArn"] == arn {
                        match s.body["Attributes"]["PendingConfirmation"] == "true" {
                            true => pending += 1,
                            false => confirmed += 1,
                        }
                    }
                }
                let mut body = rec.body.clone();
                body["Attributes"]["SubscriptionsConfirmed"] = json!(confirmed.to_string());
                body["Attributes"]["SubscriptionsPending"] = json!(pending.to_string());
                body["Attributes"]["Owner"] = json!(arn.split(':').nth(4).unwrap_or_default());
                if body != rec.body {
                    self.generic.engine().replace(&ctx.sandbox, rec, body)?;
                }
                return Ok(None);
            }
            _ => return Ok(None),
        };
        Ok(Some(OpOutput::json(out)))
    }
}
