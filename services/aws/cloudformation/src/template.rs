//! CloudFormation templates: parameters, conditions and intrinsic functions.

use crate::types;
use mcle_engine_stack::{
    nests_deeper, weight, DeletionPolicy, Output, Physical, ResourceDecl, StackCx, StackError,
    MAX_VALUE_DEPTH,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};

pub const MAX_BODY: usize = 1_000_000;
const SECTIONS: &[&str] = &[
    "AWSTemplateFormatVersion",
    "Description",
    "Metadata",
    "Parameters",
    "Mappings",
    "Conditions",
    "Rules",
    "Transform",
    "Resources",
    "Outputs",
];
const RESOURCE_KEYS: &[&str] = &[
    "Type",
    "Properties",
    "DependsOn",
    "DeletionPolicy",
    "UpdateReplacePolicy",
    "Condition",
    "Metadata",
];
const PSEUDO: &[&str] = &[
    "AWS::AccountId",
    "AWS::Region",
    "AWS::Partition",
    "AWS::StackId",
    "AWS::StackName",
    "AWS::URLSuffix",
    "AWS::NotificationARNs",
    "AWS::NoValue",
];
const MAX_DEPTH: usize = 64;
const MAX_RESOURCES: usize = 500;
/// What a template's functions may build over one operation.
const MAX_BUILT: usize = 16 * 1024 * 1024;

fn format(message: impl std::fmt::Display) -> StackError {
    StackError::new(format!("Template format error: {message}"))
}

fn failed(message: impl std::fmt::Display) -> StackError {
    StackError::new(format!("Template error: {message}"))
}

/// The template as a JSON object, its sections checked.
pub fn parse(body: &str) -> Result<Map<String, Value>, StackError> {
    if body.len() > MAX_BODY {
        return Err(format("template is larger than 1 MB"));
    }
    let v: Value = if body.trim_start().starts_with('{') {
        serde_json::from_str(body)
            .map_err(|e| format(format_args!("JSON not well-formed. ({e})")))?
    } else {
        mcle_cloud_aws::template_yaml::parse(body)
            .map_err(|e| format(format_args!("YAML not well-formed. ({e})")))?
    };
    if nests_deeper(&v, MAX_VALUE_DEPTH) {
        return Err(format("the template is nested too deeply"));
    }
    let Value::Object(mut o) = v else {
        return Err(format("the template must be an object"));
    };
    let serverless = crate::sam::declared(&o)?;
    if let Some(k) = o
        .keys()
        .find(|k| !SECTIONS.contains(&k.as_str()) && !(serverless && *k == "Globals"))
    {
        return Err(format(format_args!(
            "Invalid template property or properties [{k}]"
        )));
    }
    if o.get("Resources")
        .and_then(Value::as_object)
        .is_none_or(Map::is_empty)
    {
        return Err(format("At least one Resources member must be defined."));
    }
    if serverless {
        crate::sam::transform(&mut o)?;
    }
    Ok(o)
}

#[derive(Clone, Debug)]
pub struct Parameter {
    pub key: String,
    pub type_name: String,
    pub default: Option<String>,
    pub description: Option<String>,
    pub no_echo: bool,
    pub allowed: Vec<String>,
}

pub fn parameters(template: &Map<String, Value>) -> Result<Vec<Parameter>, StackError> {
    let mut out = Vec::new();
    for (key, p) in template
        .get("Parameters")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let type_name = p["Type"]
            .as_str()
            .ok_or_else(|| format(format_args!("parameter {key} has no Type")))?;
        let supported = matches!(
            type_name,
            "String" | "Number" | "List<Number>" | "CommaDelimitedList"
        ) || type_name == "AWS::SSM::Parameter::Value<String>";
        if !supported {
            return Err(format(format_args!(
                "MCLE does not support the parameter type {type_name} of {key}"
            )));
        }
        out.push(Parameter {
            key: key.clone(),
            type_name: type_name.to_string(),
            default: p.get("Default").map(types::text),
            description: p["Description"].as_str().map(str::to_string),
            no_echo: types::boolean(&p["NoEcho"]),
            allowed: types::list(&p["AllowedValues"]).map(types::text).collect(),
        });
    }
    Ok(out)
}

/// Checks a parameter's value against its declared constraints.
pub fn constrain(
    template: &Map<String, Value>,
    p: &Parameter,
    value: &str,
) -> Result<(), StackError> {
    let spec = &template["Parameters"][&p.key];
    let bad = |why: &str| {
        let note = spec["ConstraintDescription"].as_str().unwrap_or(why);
        Err(StackError::new(format!("Parameter {} {note}", p.key)))
    };
    let items: Vec<&str> = match p.type_name.as_str() {
        "CommaDelimitedList" | "List<Number>" => value.split(',').map(str::trim).collect(),
        _ => vec![value],
    };
    for item in items {
        if !p.allowed.is_empty() && !p.allowed.iter().any(|a| a == item) {
            return bad("must be one of AllowedValues");
        }
        if let Some(pattern) = spec["AllowedPattern"].as_str() {
            match crate::pattern::matches(pattern, item) {
                Some(true) => {}
                Some(false) => return bad("failed to satisfy its AllowedPattern"),
                None => {
                    return Err(format(format_args!(
                        "MCLE does not support the AllowedPattern of {}",
                        p.key
                    )))
                }
            }
        }
        let bound = |k: &str| {
            spec.get(k)
                .map(types::text)
                .and_then(|v| v.parse::<f64>().ok())
        };
        if bound("MinLength").is_some_and(|n| (item.chars().count() as f64) < n) {
            return bad("is shorter than MinLength");
        }
        if bound("MaxLength").is_some_and(|n| (item.chars().count() as f64) > n) {
            return bad("is longer than MaxLength");
        }
        if p.type_name.contains("Number") {
            let Ok(n) = item.parse::<f64>() else {
                return bad("must be a number");
            };
            if bound("MinValue").is_some_and(|m| n < m) || bound("MaxValue").is_some_and(|m| n > m)
            {
                return bad("is outside its allowed range");
            }
        }
    }
    Ok(())
}

/// What a template's expressions read.
pub struct Scope {
    pub account: String,
    pub region: String,
    pub stack_id: String,
    pub stack_name: String,
    pub notification_arns: Vec<String>,
    /// Values as strings, lists as arrays.
    pub parameters: BTreeMap<String, Value>,
    /// Exports other stacks made in this account and region.
    pub exports: BTreeMap<String, String>,
}

pub struct CfnTemplate {
    scope: Scope,
    mappings: Value,
    conditions: BTreeMap<String, bool>,
    resources: Vec<ResourceDecl>,
    references: BTreeMap<String, Vec<String>>,
    outputs: Map<String, Value>,
    imports: Vec<String>,
    built: AtomicUsize,
}

/// Names a `Fn::Sub` string refers to, `${!Literal}` excluded.
fn sub_names(s: &str) -> impl Iterator<Item = &str> {
    s.split("${")
        .skip(1)
        .filter_map(|rest| rest.split_once('}').map(|(name, _)| name.trim()))
        .filter(|name| !name.starts_with('!'))
}

impl CfnTemplate {
    pub fn new(template: &Map<String, Value>, scope: Scope) -> Result<CfnTemplate, StackError> {
        let mut t = CfnTemplate {
            scope,
            mappings: template.get("Mappings").cloned().unwrap_or(Value::Null),
            conditions: BTreeMap::new(),
            resources: Vec::new(),
            references: BTreeMap::new(),
            outputs: Map::new(),
            imports: Vec::new(),
            built: AtomicUsize::new(0),
        };
        let empty = Map::new();
        let object = |k: &str| template.get(k).and_then(Value::as_object).unwrap_or(&empty);
        let conditions = object("Conditions");
        for name in conditions.keys() {
            t.condition(name, conditions, 0)?;
        }
        t.rules(object("Rules"))?;

        let resources = object("Resources");
        if resources.len() > MAX_RESOURCES {
            return Err(format(format_args!(
                "a template may declare at most {MAX_RESOURCES} resources"
            )));
        }
        let mut active = Vec::new();
        for (id, r) in resources {
            if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
                return Err(format(format_args!(
                    "Resource name {id} is not alphanumeric"
                )));
            }
            let Some(o) = r.as_object() else {
                return Err(format(format_args!("Resource {id} must be an object")));
            };
            if let Some(k) = o.keys().find(|k| !RESOURCE_KEYS.contains(&k.as_str())) {
                return Err(format(format_args!(
                    "MCLE does not support {k} on resource {id}"
                )));
            }
            let Some(type_name) = r["Type"].as_str() else {
                return Err(format(format_args!(
                    "Every Resources object must contain a Type member. ({id})"
                )));
            };
            let on = match r.get("Condition").and_then(Value::as_str) {
                Some(c) => t.holds(c)?,
                None => true,
            };
            if on {
                active.push((id.clone(), type_name.to_string(), r));
            }
        }
        let types_of: BTreeMap<String, String> = active
            .iter()
            .map(|(id, ty, _)| (id.clone(), ty.clone()))
            .collect();

        for (id, type_name, r) in &active {
            let properties = t.reduce(r.get("Properties").unwrap_or(&Value::Null), 0)?;
            crate::dynamic::check(&properties)?;
            let mut refs = BTreeSet::new();
            t.walk(&properties, &types_of, &mut refs, 0)?;
            let mut depends: BTreeSet<String> = refs.clone();
            match r.get("DependsOn") {
                None => {}
                Some(Value::String(s)) => {
                    depends.insert(s.clone());
                }
                Some(Value::Array(a)) => {
                    depends.extend(a.iter().filter_map(Value::as_str).map(str::to_string));
                }
                Some(_) => {
                    return Err(format(format_args!(
                        "DependsOn of {id} must be a name or a list"
                    )))
                }
            }
            let unknown: Vec<&str> = depends
                .iter()
                .filter(|d| !types_of.contains_key(*d))
                .map(String::as_str)
                .collect();
            if !unknown.is_empty() {
                return Err(format(format_args!(
                    "Unresolved resource dependencies [{}] in the Resources block of the template",
                    unknown.join(", ")
                )));
            }
            let policy =
                |key: &str, default: DeletionPolicy| match r.get(key).map(types::text).as_deref() {
                    None => Ok(default),
                    Some("Delete") => Ok(DeletionPolicy::Delete),
                    Some("Retain") => Ok(DeletionPolicy::Retain),
                    Some("RetainExceptOnCreate") if key == "DeletionPolicy" => {
                        Ok(DeletionPolicy::RetainExceptOnCreate)
                    }
                    Some(other) => Err(format(format_args!(
                        "MCLE does not support {key} {other} on {id}"
                    ))),
                };
            t.references.insert(id.clone(), refs.into_iter().collect());
            t.resources.push(ResourceDecl {
                logical_id: id.clone(),
                type_name: type_name.clone(),
                properties,
                depends_on: depends.into_iter().collect(),
                deletion: policy("DeletionPolicy", DeletionPolicy::Delete)?,
                update_replace: policy("UpdateReplacePolicy", DeletionPolicy::Delete)?,
            });
        }

        for (key, o) in object("Outputs") {
            let on = match o.get("Condition").and_then(Value::as_str) {
                Some(c) => t.holds(c)?,
                None => true,
            };
            if !on {
                continue;
            }
            if o.get("Value").is_none() {
                return Err(format(format_args!(
                    "Outputs member {key} must have a Value"
                )));
            }
            let output = t.reduce(o, 0)?;
            let mut refs = BTreeSet::new();
            t.walk(&output["Value"], &types_of, &mut refs, 0)?;
            t.walk(&output["Export"]["Name"], &types_of, &mut refs, 0)?;
            if let Some(missing) = refs.iter().find(|d| !types_of.contains_key(*d)) {
                return Err(format(format_args!(
                    "Unresolved resource dependencies [{missing}] in the Outputs block of the template"
                )));
            }
            t.outputs.insert(key.clone(), output);
        }
        Ok(t)
    }

    fn holds(&self, name: &str) -> Result<bool, StackError> {
        self.conditions.get(name).copied().ok_or_else(|| {
            format(format_args!(
                "Unresolved dependencies [{name}]. Condition is not defined"
            ))
        })
    }

    fn condition(
        &mut self,
        name: &str,
        all: &Map<String, Value>,
        depth: usize,
    ) -> Result<bool, StackError> {
        if let Some(v) = self.conditions.get(name) {
            return Ok(*v);
        }
        let Some(expr) = all.get(name) else {
            return Err(format(format_args!("Condition {name} is not defined")));
        };
        if depth > MAX_DEPTH {
            return Err(format(format_args!("Circular condition {name}")));
        }
        let v = self.boolean(expr, all, depth + 1)?;
        self.conditions.insert(name.to_string(), v);
        Ok(v)
    }

    fn boolean(
        &mut self,
        v: &Value,
        all: &Map<String, Value>,
        depth: usize,
    ) -> Result<bool, StackError> {
        if depth > MAX_DEPTH {
            return Err(format("conditions are nested too deeply"));
        }
        if let Some(name) = v.get("Condition").and_then(Value::as_str) {
            return self.condition(name, all, depth + 1);
        }
        let Some((name, args)) = types::intrinsic(v) else {
            return Err(format("a condition must be a condition function"));
        };
        let args: Vec<&Value> = types::list(args).collect();
        match name {
            "Fn::Equals" if args.len() == 2 => {
                let none = BTreeMap::new();
                let a = self.eval(args[0], &none, 0)?;
                let b = self.eval(args[1], &none, 0)?;
                Ok(match (a.is_array(), b.is_array()) {
                    (false, false) => types::text(&a) == types::text(&b),
                    _ => a == b,
                })
            }
            "Fn::Not" if args.len() == 1 => Ok(!self.boolean(args[0], all, depth + 1)?),
            "Fn::And" | "Fn::Or" if (2..=10).contains(&args.len()) => {
                let mut out = Vec::new();
                for a in args {
                    out.push(self.boolean(a, all, depth + 1)?);
                }
                Ok(if name == "Fn::And" {
                    out.iter().all(|x| *x)
                } else {
                    out.iter().any(|x| *x)
                })
            }
            "Fn::Contains" if args.len() == 2 => {
                let none = BTreeMap::new();
                let list = self.eval(args[0], &none, 0)?;
                let item = self.eval(args[1], &none, 0)?;
                let found = types::list(&list).any(|x| types::text(x) == types::text(&item));
                Ok(found)
            }
            other => Err(format(format_args!(
                "MCLE does not support {other} in conditions"
            ))),
        }
    }

    /// Parameter assertions, such as the CDK's bootstrap version check.
    fn rules(&mut self, rules: &Map<String, Value>) -> Result<(), StackError> {
        let none = Map::new();
        for (name, rule) in rules {
            if let Some(condition) = rule.get("RuleCondition") {
                if !self.boolean(condition, &none, 0)? {
                    continue;
                }
            }
            for a in types::list(&rule["Assertions"]) {
                if !self.boolean(&a["Assert"], &none, 0)? {
                    let why = a["AssertDescription"]
                        .as_str()
                        .unwrap_or("assertion failed");
                    return Err(StackError::new(format!(
                        "Template rule {name} failed: {why}"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Takes the branch of every `Fn::If`, so that only what is used counts.
    fn reduce(&self, v: &Value, depth: usize) -> Result<Value, StackError> {
        if depth > MAX_DEPTH {
            return Err(format("the template is nested too deeply"));
        }
        if let Some(("Fn::If", args)) = types::intrinsic(v) {
            let args: Vec<&Value> = types::list(args).collect();
            let [name, yes, no] = args[..] else {
                return Err(format("Fn::If takes a condition and two values"));
            };
            let name = name
                .as_str()
                .ok_or_else(|| format("Fn::If takes a condition name"))?;
            return self.reduce(if self.holds(name)? { yes } else { no }, depth + 1);
        }
        let no_value = |x: &Value| types::intrinsic(x) == Some(("Ref", &json!("AWS::NoValue")));
        Ok(match v {
            Value::Object(o) => {
                let mut out = Map::new();
                for (k, x) in o {
                    let x = self.reduce(x, depth + 1)?;
                    if !no_value(&x) {
                        out.insert(k.clone(), x);
                    }
                }
                Value::Object(out)
            }
            Value::Array(a) => {
                let mut out = Vec::new();
                for x in a {
                    let x = self.reduce(x, depth + 1)?;
                    if !no_value(&x) {
                        out.push(x);
                    }
                }
                Value::Array(out)
            }
            scalar => scalar.clone(),
        })
    }

    /// Checks every expression can be evaluated, collecting the resources it reads.
    fn walk(
        &mut self,
        v: &Value,
        types_of: &BTreeMap<String, String>,
        refs: &mut BTreeSet<String>,
        depth: usize,
    ) -> Result<(), StackError> {
        if depth > MAX_DEPTH {
            return Err(format("the template is nested too deeply"));
        }
        let Some((name, args)) = types::intrinsic(v) else {
            match v {
                Value::Object(o) => {
                    for x in o.values() {
                        self.walk(x, types_of, refs, depth + 1)?;
                    }
                }
                Value::Array(a) => {
                    for x in a {
                        self.walk(x, types_of, refs, depth + 1)?;
                    }
                }
                _ => {}
            }
            return Ok(());
        };
        let mut uses = |this: &Self, target: &str, attribute: Option<&str>| {
            if let Some(type_name) = types_of.get(target) {
                if type_name == types::nested::TYPE {
                    if let Some(a) = attribute.filter(|a| !a.starts_with("Outputs.")) {
                        return Err(failed(format_args!(
                            "resource {target} does not support attribute type {a} in Fn::GetAtt"
                        )));
                    }
                }
                if let (Some(a), Some(def)) = (attribute, types::lookup(type_name)) {
                    if !def.attributes.contains(&a) {
                        return Err(failed(format_args!(
                            "resource {target} does not support attribute type {a} in Fn::GetAtt"
                        )));
                    }
                }
                refs.insert(target.to_string());
                return Ok(());
            }
            if attribute.is_none()
                && (this.scope.parameters.contains_key(target) || PSEUDO.contains(&target))
            {
                return Ok(());
            }
            Err(format(format_args!(
                "Unresolved resource dependencies [{target}] in the Resources block of the template"
            )))
        };
        match name {
            "Ref" => {
                let target = args.as_str().ok_or_else(|| format("Ref takes a name"))?;
                uses(self, target, None)?;
            }
            "Fn::GetAtt" => {
                let (target, attribute) = get_att(args)?;
                uses(self, &target, Some(&attribute))?;
            }
            "Fn::Sub" => {
                let (s, vars) = sub_args(args)?;
                for n in sub_names(s) {
                    if vars.is_some_and(|m| m.contains_key(n)) {
                        continue;
                    }
                    match n.split_once('.') {
                        Some((target, attribute)) => uses(self, target, Some(attribute))?,
                        None => uses(self, n, None)?,
                    }
                }
                for x in vars.into_iter().flat_map(Map::values) {
                    self.walk(x, types_of, refs, depth + 1)?;
                }
            }
            "Fn::ImportValue" => {
                let export = types::text(&self.eval(args, &BTreeMap::new(), 0)?);
                if !self.scope.exports.contains_key(&export) {
                    return Err(StackError::new(format!("No export named {export} found.")));
                }
                self.imports.push(export);
                self.imports.sort();
                self.imports.dedup();
            }
            "Fn::Join" | "Fn::Select" | "Fn::Split" | "Fn::GetAZs" | "Fn::Base64"
            | "Fn::FindInMap" => self.walk(args, types_of, refs, depth + 1)?,
            other => return Err(failed(format_args!("MCLE does not support {other} here"))),
        }
        Ok(())
    }

    fn lookup(&self, name: &str, done: &BTreeMap<String, Physical>) -> Result<Value, StackError> {
        if let Some(p) = done.get(name) {
            return Ok(json!(p.id));
        }
        if let Some(v) = self.scope.parameters.get(name) {
            return Ok(v.clone());
        }
        let s = &self.scope;
        Ok(match name {
            "AWS::AccountId" => json!(s.account),
            "AWS::Region" => json!(s.region),
            "AWS::Partition" => json!("aws"),
            "AWS::URLSuffix" => json!("amazonaws.com"),
            "AWS::StackId" => json!(s.stack_id),
            "AWS::StackName" => json!(s.stack_name),
            "AWS::NotificationARNs" => json!(s.notification_arns),
            "AWS::NoValue" => Value::Null,
            other => return Err(StackError::new(format!("{other} has no value yet"))),
        })
    }

    fn attribute(
        &self,
        target: &str,
        attribute: &str,
        done: &BTreeMap<String, Physical>,
    ) -> Result<Value, StackError> {
        let p = done
            .get(target)
            .ok_or_else(|| StackError::new(format!("{target} has no value yet")))?;
        match p.attributes.get(attribute) {
            Some(v) if !v.is_null() => Ok(v.clone()),
            _ => Err(StackError::new(format!(
                "Attribute '{attribute}' does not exist for {target}"
            ))),
        }
    }

    fn charge(&self, bytes: usize) -> Result<(), StackError> {
        let before = self.built.fetch_add(bytes, Ordering::Relaxed);
        if before.saturating_add(bytes) > MAX_BUILT {
            return Err(failed(
                "the template's functions build more than 16 MB of values",
            ));
        }
        Ok(())
    }

    /// Evaluates `v`; what its functions build is counted and measured.
    fn eval(
        &self,
        v: &Value,
        done: &BTreeMap<String, Physical>,
        depth: usize,
    ) -> Result<Value, StackError> {
        let out = self.eval_one(v, done, depth)?;
        if types::intrinsic(v).is_some() {
            if nests_deeper(&out, MAX_VALUE_DEPTH) {
                return Err(failed("a function builds a value nested too deeply"));
            }
            self.charge(weight(&out))?;
        }
        Ok(out)
    }

    fn eval_one(
        &self,
        v: &Value,
        done: &BTreeMap<String, Physical>,
        depth: usize,
    ) -> Result<Value, StackError> {
        if depth > MAX_DEPTH {
            return Err(format("the template is nested too deeply"));
        }
        let Some((name, args)) = types::intrinsic(v) else {
            return Ok(match v {
                Value::Object(o) => {
                    let mut out = Map::new();
                    for (k, x) in o {
                        let x = self.eval(x, done, depth + 1)?;
                        if !x.is_null() {
                            out.insert(k.clone(), x);
                        }
                    }
                    Value::Object(out)
                }
                Value::Array(a) => {
                    let mut out = Vec::new();
                    for x in a {
                        let x = self.eval(x, done, depth + 1)?;
                        if !x.is_null() {
                            out.push(x);
                        }
                    }
                    Value::Array(out)
                }
                scalar => scalar.clone(),
            });
        };
        let text = |x: Value| match x {
            Value::Array(_) | Value::Object(_) => {
                Err(failed(format_args!("{name} needs a string value")))
            }
            other => Ok(types::text(&other)),
        };
        let arg = |i: usize| {
            args.get(i)
                .ok_or_else(|| format(format_args!("{name} is missing an argument")))
        };
        Ok(match name {
            "Ref" => self.lookup(args.as_str().unwrap_or_default(), done)?,
            "Fn::GetAtt" => {
                let (target, attribute) = get_att(args)?;
                self.attribute(&target, &attribute, done)?
            }
            "Fn::Join" => {
                let separator = arg(0)?
                    .as_str()
                    .ok_or_else(|| format("Fn::Join needs a delimiter"))?;
                let Value::Array(items) = self.eval(arg(1)?, done, depth + 1)? else {
                    return Err(failed("Fn::Join needs a list"));
                };
                let items: Result<Vec<String>, _> = items.into_iter().map(text).collect();
                let items = items?;
                if separator.len().saturating_mul(items.len()) > MAX_BUILT {
                    return Err(failed("Fn::Join builds too long a string"));
                }
                json!(items.join(separator))
            }
            "Fn::Sub" => {
                let (s, vars) = sub_args(args)?;
                let mut out = String::new();
                let mut rest = s;
                while let Some(start) = rest.find("${") {
                    out.push_str(&rest[..start]);
                    let Some(end) = rest[start..].find('}') else {
                        rest = &rest[start..];
                        break;
                    };
                    let n = rest[start + 2..start + end].trim();
                    if let Some(literal) = n.strip_prefix('!') {
                        out.push_str(&format!("${{{literal}}}"));
                    } else if let Some(x) = vars.and_then(|m| m.get(n)) {
                        out.push_str(&text(self.eval(x, done, depth + 1)?)?);
                    } else if let Some((target, attribute)) = n.split_once('.') {
                        out.push_str(&text(self.attribute(target, attribute, done)?)?);
                    } else {
                        out.push_str(&text(self.lookup(n, done)?)?);
                    }
                    rest = &rest[start + end + 1..];
                    // Each name may stand for a large value.
                    if out.len() > MAX_BUILT {
                        return Err(failed("Fn::Sub builds too long a string"));
                    }
                }
                out.push_str(rest);
                json!(out)
            }
            "Fn::Select" => {
                let index = text(self.eval(arg(0)?, done, depth + 1)?)?;
                let Value::Array(items) = self.eval(arg(1)?, done, depth + 1)? else {
                    return Err(failed("Fn::Select needs a list"));
                };
                index
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| items.get(i).cloned())
                    .ok_or_else(|| failed("Fn::Select cannot select nonexistent value"))?
            }
            "Fn::Split" => {
                let separator = arg(0)?
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format("Fn::Split needs a delimiter"))?;
                let s = text(self.eval(arg(1)?, done, depth + 1)?)?;
                json!(s.split(separator).collect::<Vec<_>>())
            }
            "Fn::GetAZs" => {
                let region = text(self.eval(args, done, depth + 1)?)?;
                let region = if region.is_empty() {
                    self.scope.region.clone()
                } else {
                    region
                };
                json!(["a", "b", "c"].map(|z| format!("{region}{z}")))
            }
            "Fn::Base64" => {
                use base64::Engine;
                let s = text(self.eval(args, done, depth + 1)?)?;
                json!(base64::engine::general_purpose::STANDARD.encode(s))
            }
            "Fn::FindInMap" => {
                let mut keys = Vec::new();
                for i in 0..3 {
                    keys.push(text(self.eval(arg(i)?, done, depth + 1)?)?);
                }
                self.mappings
                    .get(&keys[0])
                    .and_then(|m| m.get(&keys[1]))
                    .and_then(|m| m.get(&keys[2]))
                    .cloned()
                    .ok_or_else(|| {
                        failed(format_args!(
                            "Unable to get mapping for {}::{}::{}",
                            keys[0], keys[1], keys[2]
                        ))
                    })?
            }
            "Fn::ImportValue" => {
                let export = text(self.eval(args, done, depth + 1)?)?;
                json!(self
                    .scope
                    .exports
                    .get(&export)
                    .ok_or_else(|| StackError::new(format!("No export named {export} found.")))?)
            }
            other => return Err(failed(format_args!("MCLE does not support {other} here"))),
        })
    }
}

fn get_att(args: &Value) -> Result<(String, String), StackError> {
    let pair = match args {
        Value::String(s) => s
            .split_once('.')
            .map(|(a, b)| (a.to_string(), b.to_string())),
        Value::Array(a) if a.len() == 2 => a[0]
            .as_str()
            .zip(a[1].as_str())
            .map(|(a, b)| (a.to_string(), b.to_string())),
        _ => None,
    };
    pair.ok_or_else(|| format("Fn::GetAtt takes a resource name and an attribute name"))
}

/// A `Fn::Sub` template string and its variable map, if it has one.
type Sub<'a> = (&'a str, Option<&'a Map<String, Value>>);

fn sub_args(args: &Value) -> Result<Sub<'_>, StackError> {
    match args {
        Value::String(s) => Ok((s, None)),
        Value::Array(a) if a.len() == 2 => match (a[0].as_str(), a[1].as_object()) {
            (Some(s), Some(m)) => Ok((s, Some(m))),
            _ => Err(format("Fn::Sub takes a string and a map")),
        },
        _ => Err(format("Fn::Sub takes a string, or a string and a map")),
    }
}

#[async_trait::async_trait]
impl mcle_engine_stack::Template for CfnTemplate {
    fn resources(&self) -> Vec<ResourceDecl> {
        self.resources.clone()
    }

    fn references(&self, decl: &ResourceDecl) -> Vec<String> {
        self.references
            .get(&decl.logical_id)
            .cloned()
            .unwrap_or_default()
    }

    fn resolve(&self, v: &Value, done: &BTreeMap<String, Physical>) -> Result<Value, StackError> {
        let out = self.eval(v, done, 0)?;
        if nests_deeper(&out, MAX_VALUE_DEPTH) {
            return Err(failed("a property is nested too deeply"));
        }
        Ok(out)
    }

    fn outputs(&self, done: &BTreeMap<String, Physical>) -> Result<Vec<Output>, StackError> {
        let mut out = Vec::new();
        for (key, o) in &self.outputs {
            let string = |v: &Value| match self.eval(v, done, 0)? {
                Value::Array(_) | Value::Object(_) | Value::Null => Err(failed(format_args!(
                    "every Value member of output {key} must be a string"
                ))),
                other => Ok(types::text(&other)),
            };
            let export = match o["Export"].get("Name") {
                Some(n) => Some(string(n)?),
                None => None,
            };
            out.push(Output {
                key: key.clone(),
                value: json!(string(&o["Value"])?),
                export,
                description: o["Description"].as_str().map(str::to_string),
            });
        }
        Ok(out)
    }

    fn imports(&self) -> Vec<String> {
        self.imports.clone()
    }

    async fn expand(&self, cx: &StackCx, v: Value) -> Result<Value, StackError> {
        crate::dynamic::expand(cx, v).await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn build(template: Value) -> Result<CfnTemplate, StackError> {
        let template = parse(&template.to_string())?;
        CfnTemplate::new(
            &template,
            Scope {
                account: "000000000000".into(),
                region: "us-east-1".into(),
                stack_id: "id".into(),
                stack_name: "s".into(),
                notification_arns: Vec::new(),
                parameters: BTreeMap::new(),
                exports: BTreeMap::new(),
            },
        )
    }

    /// Hostile input must be refused, not exhaust the stack, which is small here to show it.
    fn on_a_small_stack(f: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(f)
            .unwrap()
            .join()
            .unwrap();
    }

    fn queue(properties: Value) -> Value {
        json!({"Resources": {"Q": {"Type": "AWS::SQS::Queue", "Properties": properties}}})
    }

    fn resolved(template: Value) -> Result<Value, StackError> {
        use mcle_engine_stack::Template;
        let t = build(template)?;
        let properties = t.resources()[0].properties.clone();
        t.resolve(&properties, &BTreeMap::new())
    }

    #[test]
    fn refuses_deeply_nested_documents() {
        on_a_small_stack(|| {
            let n = 100_000;
            let block: String = (0..2000)
                .map(|i| format!("{}a:\n", " ".repeat(i)))
                .collect();
            let bodies = [
                format!("a: {}{}", "[".repeat(n), "]".repeat(n)),
                format!("a: {}1{}", "{a: ".repeat(n), "}".repeat(n)),
                format!("a:\n {}1", "- ".repeat(n)),
                block,
                format!("a: {}x{}", "!Base64 [".repeat(n), "]".repeat(n)),
                // Within the reader's own limit, but twice as deep as written.
                format!("a: {}x{}", "!GetAtt [".repeat(40), "]".repeat(40)),
                format!("{{\"a\":{}{}}}", "[".repeat(n), "]".repeat(n)),
                format!("{{\"a\":{}{}}}", "[".repeat(100), "]".repeat(100)),
            ];
            for body in bodies {
                assert!(parse(&body).is_err(), "{}", &body[..40]);
            }
        });
    }

    #[test]
    fn refuses_conditions_that_reach_themselves() {
        on_a_small_stack(|| {
            for conditions in [
                json!({"A": {"Fn::Not": [{"Condition": "A"}]}}),
                json!({"A": {"Fn::And": [{"Condition": "B"}, {"Condition": "B"}]},
                       "B": {"Fn::Or": [{"Condition": "A"}, {"Condition": "A"}]}}),
            ] {
                let mut t = queue(json!({}));
                t["Conditions"] = conditions;
                assert!(build(t).is_err());
            }
        });
    }

    #[test]
    fn bounds_what_functions_build() {
        on_a_small_stack(|| {
            let big = "x".repeat(200_000);
            let many = "${a}".repeat(10_000);
            let sub = queue(json!({"QueueName": {"Fn::Sub": [many, {"a": big}]}}));
            let join = queue(json!({"QueueName": {"Fn::Join": [big, vec!["y"; 10_000]]}}));
            let mut map = queue(json!({"Tags": vec![
                json!({"Fn::FindInMap": ["m", "k", "v"]}); 200
            ]}));
            map["Mappings"] = json!({"m": {"k": {"v": big}}});
            for t in [sub, join, map] {
                let e = resolved(t).unwrap_err();
                assert!(
                    e.message.contains("too long") || e.message.contains("16 MB"),
                    "{}",
                    e.message
                );
            }
            let mut deep = json!("x");
            for _ in 0..60 {
                deep = json!([deep]);
            }
            let mut t = queue(json!({"Tags": {"Fn::FindInMap": ["m", "k", "v"]}}));
            for _ in 0..10 {
                t["Resources"]["Q"]["Properties"] = json!({"a": t["Resources"]["Q"]["Properties"]});
            }
            t["Mappings"] = json!({"m": {"k": {"v": deep}}});
            assert!(resolved(t).is_err());
        });
    }

    #[test]
    fn bounds_resources_and_dynamic_references() {
        let resources: Map<String, Value> = (0..501)
            .map(|i| (format!("Q{i}"), json!({"Type": "AWS::SQS::Queue"})))
            .collect();
        assert!(build(json!({ "Resources": resources })).is_err());
        let refs = "{{resolve:ssm:p}}".repeat(61);
        assert!(build(queue(json!({ "QueueName": refs }))).is_err());
    }
}
