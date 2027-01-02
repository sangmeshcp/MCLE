//! The structure rules of a pipeline declaration.

use mcle_sdk::CloudError;
use serde_json::{json, Value};
use std::collections::BTreeSet;

const CATEGORIES: [&str; 7] = [
    "Source", "Build", "Test", "Deploy", "Invoke", "Approval", "Compute",
];

fn structure(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidStructureException")
}

fn stage_error(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidStageDeclarationException")
}

fn action_error(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidActionDeclarationException")
}

pub fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".@-_".contains(c))
}

fn default(object: &mut Value, member: &str, value: Value) {
    if let Some(o) = object.as_object_mut() {
        o.entry(member).or_insert(value);
    }
}

/// Checks a declaration and fills in what AWS answers when it is left out.
pub fn check(pipeline: &mut Value) -> Result<(), CloudError> {
    if !pipeline["name"].as_str().is_some_and(name_ok) {
        return Err(structure("Invalid pipeline name"));
    }
    if !pipeline["roleArn"]
        .as_str()
        .is_some_and(|r| r.starts_with("arn:aws:iam::") && r.contains(":role/"))
    {
        return Err(structure("roleArn must be an IAM role ARN"));
    }
    let (one, many) = (&pipeline["artifactStore"], &pipeline["artifactStores"]);
    if one.is_null() == many.is_null() {
        return Err(structure("give artifactStore or artifactStores"));
    }
    let stores: Vec<&Value> = match many.as_object() {
        Some(m) => m.values().collect(),
        None => vec![one],
    };
    if stores
        .iter()
        .any(|s| s["type"] != "S3" || s["location"].as_str().unwrap_or_default().is_empty())
    {
        return Err(structure("an artifact store is an S3 bucket"));
    }
    default(pipeline, "executionMode", json!("SUPERSEDED"));
    default(pipeline, "pipelineType", json!("V1"));

    let stages = pipeline["stages"]
        .as_array_mut()
        .filter(|s| s.len() >= 2)
        .ok_or_else(|| structure("Pipeline has only one stage; it needs at least two"))?;
    let mut names = BTreeSet::new();
    let mut artifacts: BTreeSet<String> = BTreeSet::new();
    for (i, stage) in stages.iter_mut().enumerate() {
        let name = stage["name"].as_str().unwrap_or_default().to_string();
        if !name_ok(&name) || !names.insert(name.clone()) {
            return Err(stage_error(format!(
                "Invalid or repeated stage name: {name}"
            )));
        }
        let actions = stage["actions"]
            .as_array_mut()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| stage_error(format!("Stage {name} has no actions")))?;
        actions.sort_by_key(|a| a["runOrder"].as_u64().unwrap_or(1));
        let mut seen = BTreeSet::new();
        let mut produced = Vec::new();
        for action in actions.iter_mut() {
            let id = action["name"].as_str().unwrap_or_default().to_string();
            if !name_ok(&id) || !seen.insert(id.clone()) {
                return Err(action_error(format!(
                    "Invalid or repeated action name: {id}"
                )));
            }
            let kind = &action["actionTypeId"];
            let category = kind["category"].as_str().unwrap_or_default();
            let complete = ["owner", "provider", "version"]
                .iter()
                .all(|m| kind[*m].as_str().is_some_and(|v| !v.is_empty()));
            if !CATEGORIES.contains(&category)
                || !complete
                || !["AWS", "ThirdParty", "Custom"]
                    .contains(&kind["owner"].as_str().unwrap_or_default())
            {
                return Err(action_error(format!(
                    "Action {id} has an invalid actionTypeId"
                )));
            }
            if (i == 0) != (category == "Source") {
                return Err(structure(
                    "only the first stage has Source actions, and it has nothing else",
                ));
            }
            default(action, "runOrder", json!(1));
            default(action, "configuration", json!({}));
            default(action, "outputArtifacts", json!([]));
            default(action, "inputArtifacts", json!([]));
            for input in action["inputArtifacts"].as_array().into_iter().flatten() {
                let wanted = input["name"].as_str().unwrap_or_default();
                if !artifacts.contains(wanted) {
                    return Err(structure(format!(
                        "Action {id} uses artifact {wanted}, which no earlier action produces"
                    )));
                }
            }
            for output in action["outputArtifacts"].as_array().into_iter().flatten() {
                produced.push(output["name"].as_str().unwrap_or_default().to_string());
            }
        }
        for artifact in produced {
            if !artifacts.insert(artifact.clone()) {
                return Err(structure(format!("Artifact {artifact} is produced twice")));
            }
        }
    }
    Ok(())
}
