use crate::manifest::load_all;
use crate::markers::{satisfies, verified};
use crate::resolve::resolve;
use anyhow::{bail, Result};

pub fn run() -> Result<()> {
    let mut errors = Vec::new();
    let mut n = 0;
    for e in load_all()? {
        let r = resolve(&e)?;
        let v = verified(&e);
        let id = format!("{}/{}", e.toml.service.cloud, e.toml.service.name);
        if e.toml
            .service
            .known_gaps
            .iter()
            .any(|g| g.trim().is_empty())
        {
            errors.push(format!("{id}: empty entry in `known_gaps`"));
        }
        let (_, lacking) = crate::fixtures::level3(&e.toml.service.cloud, &e.toml.service.name);
        errors.extend(
            lacking
                .into_iter()
                .map(|m| format!("{id}: its parity recording lacks {m}")),
        );
        for k in &r.unknown_overrides {
            errors.push(format!(
                "{id}: [ops.{k}] does not match any operation in the spec"
            ));
        }
        errors.extend(
            crate::permissions::check(&e, &r)?
                .into_iter()
                .map(|m| format!("{id}/{m}")),
        );
        for op in &r.ops {
            n += 1;
            if op.iam_action.trim().is_empty() {
                errors.push(format!("{id}/{}: missing iam_action", op.name));
            }
            if let (Some(cat), false) = (&r.catalog, op.level == "L0") {
                if !cat.actions.is_empty()
                    && !op.iam_action.contains('{')
                    && !op.iam_action.starts_with("none:")
                    && !cat.actions.iter().any(|a| a == &op.iam_action)
                {
                    errors.push(format!(
                        "{id}/{}: iam_action `{}` not in IAM catalog",
                        op.name, op.iam_action
                    ));
                }
            }
            if !["L0", "L1", "L2", "L3"].contains(&op.level.as_str()) {
                errors.push(format!("{id}/{}: bad level `{}`", op.name, op.level));
            }
            if op.level != "L0" && op.crud.is_none() && !op.custom {
                errors.push(format!(
                    "{id}/{}: claims {} but has no CRUD binding and is not `custom`",
                    op.name, op.level
                ));
            }
            if op.custom && e.toml.service.facade != "custom" {
                errors.push(format!(
                    "{id}/{}: `custom = true` requires `facade = \"custom\"`",
                    op.name
                ));
            }
            if op.level != "L0" && !satisfies(v.get(&op.name), &op.level) {
                let need = match op.level.as_str() {
                    "L3" => "a parity recording of its `verifies(L3)` cases, without an allowance"
                        .to_string(),
                    l => format!("a `verifies({l})` test marker"),
                };
                errors.push(format!(
                    "{id}/{}: claims {} without {need}",
                    op.name, op.level
                ));
            }
            if op.emits.iter().any(|x| x.trim().is_empty()) {
                errors.push(format!("{id}/{}: empty event kind in `emits`", op.name));
            }
        }
    }
    if !errors.is_empty() {
        bail!("manifest lint failed:\n  {}", errors.join("\n  "));
    }
    println!("lint-manifests: ok ({n} ops)");
    Ok(())
}
