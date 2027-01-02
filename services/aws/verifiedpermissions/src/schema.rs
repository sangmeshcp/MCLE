//! The Cedar schema in its JSON format: kept as given, and read for its entity types, actions
//! and action groups. It is not a type checker.

use crate::cedar::{ActionScope, Entities, Policy, Scope, Target, Uid};
use crate::{invalid, text};
use mcle_sdk::CloudError;
use serde_json::{Map, Value};
use std::collections::BTreeSet;

#[derive(Default)]
pub(crate) struct Schema {
    pub namespaces: Vec<String>,
    types: BTreeSet<String>,
    /// Each action and the action groups it is in.
    actions: Vec<(Uid, Vec<Uid>)>,
}

fn qualified(namespace: &str, name: &str) -> String {
    match namespace.is_empty() || name.contains("::") {
        true => name.to_string(),
        false => format!("{namespace}::{name}"),
    }
}

impl Schema {
    pub fn parse(source: &str) -> Result<Schema, CloudError> {
        if source.len() > 100_000 {
            return Err(invalid("The schema is longer than 100000 characters"));
        }
        let all: Map<String, Value> = serde_json::from_str(source)
            .map_err(|e| invalid(format!("The schema is not a JSON object: {e}")))?;
        let mut out = Schema::default();
        for (namespace, body) in &all {
            let (Some(types), Some(actions)) =
                (body["entityTypes"].as_object(), body["actions"].as_object())
            else {
                return Err(invalid(format!(
                    "The namespace `{namespace}` needs entityTypes and actions"
                )));
            };
            out.namespaces.push(namespace.clone());
            out.types
                .extend(types.keys().map(|t| qualified(namespace, t)));
            let action = qualified(namespace, "Action");
            for (id, definition) in actions {
                let groups = definition["memberOf"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|g| Uid {
                        ty: match g["type"].as_str() {
                            Some(ty) => qualified(namespace, ty),
                            None => action.clone(),
                        },
                        id: text(&g["id"]).to_string(),
                    })
                    .collect();
                out.actions.push((
                    Uid {
                        ty: action.clone(),
                        id: id.clone(),
                    },
                    groups,
                ));
            }
        }
        Ok(out)
    }

    /// Adds the schema's action groups to a request's entities.
    pub fn add_actions(&self, entities: &mut Entities) {
        for (action, groups) in &self.actions {
            entities
                .entry(action.clone())
                .or_default()
                .parents
                .extend(groups.iter().cloned());
        }
    }

    /// Refuses a policy whose scope names what the schema does not have.
    pub fn check(&self, policy: &Policy) -> Result<(), CloudError> {
        let known_type = |ty: &str| match self.types.contains(ty) {
            true => Ok(()),
            false => Err(invalid(format!("The schema has no entity type {ty}"))),
        };
        for scope in [&policy.principal, &policy.resource] {
            match scope {
                Scope::Eq(Target::Entity(e)) | Scope::In(Target::Entity(e)) => known_type(&e.ty)?,
                Scope::Is(ty, within) => {
                    known_type(ty)?;
                    if let Some(Target::Entity(e)) = within {
                        known_type(&e.ty)?;
                    }
                }
                _ => {}
            }
        }
        let actions: Vec<&Uid> = match &policy.action {
            ActionScope::Any => Vec::new(),
            ActionScope::Eq(a) => vec![a],
            ActionScope::In(all) => all.iter().collect(),
        };
        for a in actions {
            if !self.actions.iter().any(|(known, _)| known == a) {
                return Err(invalid(format!(
                    "The schema has no action {}::\"{}\"",
                    a.ty, a.id
                )));
            }
        }
        Ok(())
    }
}
