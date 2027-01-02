//! Runs an experiment: starts each action once those it follows have finished, calls the
//! services as the experiment's role, and stops when a stop condition's alarm is in ALARM.

use crate::template::{seconds, selected};
use crate::{conflict, invalid, missing, public, tags, text, Fis, Place};
use mcle_cloud_aws::targets::{error_text, invoke, resource_id, role_principal, As, Call};
use mcle_sdk::{Body, CloudError, OpInput, OpOutput};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use std::time::Duration;

const TICK: Duration = Duration::from_millis(100);

fn finished(status: &Value) -> bool {
    matches!(
        text(status),
        "completed" | "stopped" | "failed" | "cancelled"
    )
}

fn body_of(out: OpOutput) -> Value {
    match out.body {
        Body::Json(v) => v,
        Body::Text { data, .. } => {
            mcle_cloud_aws::xml::parse(data.as_bytes()).unwrap_or(Value::Null)
        }
        // CloudWatch answers in CBOR by default.
        Body::Bytes { data, .. } => serde_json::from_slice(&data)
            .ok()
            .or_else(|| mcle_cloud_aws::cbor::decode(&data).ok())
            .unwrap_or(Value::Null),
        Body::Empty => Value::Null,
    }
}

/// Every string found under a member called `name`, at any depth.
fn collect(v: &Value, name: &str, out: &mut Vec<String>) {
    match v {
        Value::Object(o) => {
            for (k, v) in o {
                match v.as_str() {
                    Some(s) if k == name => out.push(s.to_string()),
                    _ => collect(v, name, out),
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|v| collect(v, name, out)),
        _ => {}
    }
}

impl Fis {
    async fn call(
        &self,
        place: &Place,
        experiment: &Value,
        call: Call,
    ) -> Result<Value, CloudError> {
        let role = text(&experiment["roleArn"]);
        let arn = text(&experiment["arn"]);
        let who = As {
            sandbox: &place.sb,
            principal: role_principal(role, "fis", text(&experiment["id"]), arn),
            origin: resource_id(arn),
            depth: 1,
        };
        invoke(&self.host, who, arn, call).await.map(body_of)
    }

    /// The ARNs a target stands for.
    async fn resolve(
        &self,
        place: &Place,
        experiment: &Value,
        target: &Value,
    ) -> Result<Vec<String>, CloudError> {
        let mut arns: Vec<String> = Vec::new();
        if let Some(given) = target["resourceArns"].as_array() {
            arns.extend(given.iter().map(|a| text(a).to_string()));
        }
        if let Some(tags) = target["resourceTags"].as_object() {
            let filters: Vec<Value> = tags
                .iter()
                .map(|(k, v)| json!({"Name": format!("tag:{k}"), "Value": [v]}))
                .collect();
            let call = Call::new("ec2", "DescribeInstances", json!({ "Filter": filters }));
            let mut ids = Vec::new();
            collect(
                &self.call(place, experiment, call).await?,
                "instanceId",
                &mut ids,
            );
            arns.extend(ids.iter().map(|id| {
                format!(
                    "arn:aws:ec2:{}:{}:instance/{id}",
                    place.region, place.account
                )
            }));
        }
        let mode = text(&target["selectionMode"]);
        let count = selected(mode, arns.len()).unwrap_or(0);
        if count < arns.len() {
            let mut keyed: Vec<(String, String)> = arns
                .into_iter()
                .map(|a| (self.host.ids.uuid().to_string(), a))
                .collect();
            keyed.sort();
            arns = keyed.into_iter().take(count).map(|(_, a)| a).collect();
        }
        Ok(arns)
    }

    fn instances(arns: &[Value], op: &str) -> Call {
        let ids: Vec<&str> = arns
            .iter()
            .map(|a| text(a).rsplit('/').next().unwrap_or_default())
            .collect();
        Call::new("ec2", op, json!({ "InstanceId": ids }))
    }

    async fn act(
        &self,
        place: &Place,
        experiment: &Value,
        action: &Value,
    ) -> Result<(), CloudError> {
        let id = text(&action["actionId"]);
        let target = |key: &str| {
            experiment["targets"][text(&action["targets"][key])]["resourceArns"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        };
        let op = match id {
            "aws:fis:wait" => return Ok(()),
            "aws:ec2:stop-instances" => "StopInstances",
            "aws:ec2:reboot-instances" => "RebootInstances",
            "aws:ec2:terminate-instances" => "TerminateInstances",
            _ => {
                for arn in target("Tasks") {
                    // arn:…:task/{cluster}/{id}
                    let mut parts = text(&arn).split('/').skip(1);
                    let cluster = parts.next().unwrap_or_default();
                    let body = json!({"cluster": cluster, "task": arn,
                                      "reason": "Stopped by an FIS experiment"});
                    self.call(place, experiment, Call::new("ecs", "StopTask", body))
                        .await?;
                }
                return Ok(());
            }
        };
        let call = Self::instances(&target("Instances"), op);
        self.call(place, experiment, call).await.map(|_| ())
    }

    /// The alarm of a stop condition that is in ALARM, if one is.
    async fn alarmed(&self, place: &Place, experiment: &Value) -> Result<bool, CloudError> {
        for condition in experiment["stopConditions"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if condition["source"] != "aws:cloudwatch:alarm" {
                continue;
            }
            let name = text(&condition["value"])
                .split_once(":alarm:")
                .map(|(_, n)| n)
                .unwrap_or_default();
            let call = Call::new(
                "cloudwatch",
                "DescribeAlarms",
                json!({"AlarmNames": [name], "AlarmTypes": ["MetricAlarm", "CompositeAlarm"]}),
            );
            let mut states = Vec::new();
            collect(
                &self.call(place, experiment, call).await?,
                "StateValue",
                &mut states,
            );
            if states.is_empty() {
                return Err(invalid(format!(
                    "The stop condition alarm {name} does not exist"
                )));
            }
            if states.iter().any(|s| s == "ALARM") {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) async fn start_experiment(
        self: &Arc<Self>,
        place: &Place,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let (_, template) = self.template(place, text(&b["experimentTemplateId"]))?;
        let token = text(&b["clientToken"]);
        let mode = b["experimentOptions"]["actionsMode"]
            .as_str()
            .unwrap_or("run-all");
        if !matches!(mode, "run-all" | "skip-all") {
            return Err(invalid("actionsMode must be run-all or skip-all"));
        }
        let existing = self
            .experiments
            .list(&place.sb, &place.key(""))
            .into_iter()
            .find(|(_, e)| !token.is_empty() && e["_token"] == token);
        if let Some((_, e)) = existing {
            return Ok(json!({ "experiment": public(&e) }));
        }
        let id = format!("EXP{}", self.host.ids.alnum(16));
        let mut experiment = json!({
            "id": id,
            "arn": place.arn(&format!("experiment/{id}")),
            "experimentTemplateId": template["id"],
            "roleArn": template["roleArn"],
            "targets": template["targets"],
            "actions": template["actions"],
            "stopConditions": template["stopConditions"],
            "creationTime": self.now(),
            "tags": tags(&b["tags"], Map::new())?,
            "experimentOptions": {
                "accountTargeting": "single-account",
                "emptyTargetResolutionMode": template["experimentOptions"]
                    ["emptyTargetResolutionMode"].as_str().unwrap_or("fail"),
                "actionsMode": mode,
            },
            "state": {"status": "initiating", "reason": "Experiment is initiating."},
            "_token": token,
        });

        let mut empty = None;
        let names: Vec<String> = experiment["targets"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, _)| k.clone())
            .collect();
        for name in names {
            let target = experiment["targets"][&name].clone();
            let arns = self.resolve(place, &experiment, &target).await?;
            if arns.is_empty() {
                empty = Some(name.clone());
            }
            experiment["targets"][&name]["resourceArns"] = json!(arns);
        }
        for (_, action) in experiment["actions"].as_object_mut().into_iter().flatten() {
            action["state"] = json!({"status": "pending", "reason": "Initial state"});
        }
        if let (Some(name), "fail") = (
            &empty,
            text(&experiment["experimentOptions"]["emptyTargetResolutionMode"]),
        ) {
            let reason = format!("Target resolution returned an empty set for {name}.");
            experiment["state"] = json!({"status": "failed", "reason": reason});
            experiment["endTime"] = json!(self.now());
        } else {
            experiment["startTime"] = json!(self.now());
        }
        let key = place.key(&id);
        self.experiments.put(&place.sb, &key, &experiment)?;
        let answer = json!({ "experiment": public(&experiment) });
        if experiment["state"]["status"] != "failed" {
            let live = format!("{}/{key}", place.sb.0);
            self.live
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(live.clone());
            let fis = self.clone();
            let place = place.clone();
            tokio::spawn(async move {
                fis.run(&place, &key).await;
                fis.live
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&live);
            });
        }
        Ok(answer)
    }

    fn set_action(experiment: &mut Value, name: &str, status: &str, reason: &str) {
        experiment["actions"][name]["state"] = json!({"status": status, "reason": reason});
    }

    /// Applies one step of the experiment; false once it has ended.
    async fn step(&self, place: &Place, key: &str) -> bool {
        let Some(mut e) = self.experiments.get(&place.sb, key) else {
            return false;
        };
        if finished(&e["state"]["status"]) {
            return false;
        }
        let stop_asked = e["state"]["status"] == "stopping";
        let alarm = match stop_asked {
            true => Ok(false),
            false => self.alarmed(place, &e).await,
        };
        let halt = match &alarm {
            Ok(true) => Some(("stopped", "A stop condition was met.".to_string())),
            Ok(false) if stop_asked => Some(("stopped", "Experiment stopped by user.".to_string())),
            Ok(false) => None,
            Err(err) => Some(("failed", error_text(err).1)),
        };
        let now = self.now();
        let mode = text(&e["experimentOptions"]["actionsMode"]).to_string();
        let names: Vec<String> = e["actions"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, _)| k.clone())
            .collect();
        let mut failure = None;
        for name in &names {
            let action = e["actions"][name].clone();
            let status = text(&action["state"]["status"]).to_string();
            if finished(&action["state"]["status"]) {
                continue;
            }
            let waits = action["startAfter"]
                .as_array()
                .into_iter()
                .flatten()
                .all(|w| e["actions"][text(w)]["state"]["status"] == "completed");
            if status == "pending" {
                if halt.is_some() {
                    Self::set_action(&mut e, name, "cancelled", "The experiment ended.");
                    continue;
                }
                if !waits {
                    continue;
                }
                e["actions"][name]["startTime"] = json!(now);
                if mode == "skip-all" {
                    Self::set_action(&mut e, name, "completed", "Skipped by actionsMode.");
                    e["actions"][name]["endTime"] = json!(now);
                    continue;
                }
                match self.act(place, &e, &action).await {
                    Ok(()) => Self::set_action(&mut e, name, "running", "Action is running."),
                    Err(err) => {
                        let (code, message) = error_text(&err);
                        Self::set_action(&mut e, name, "failed", &format!("{code}: {message}"));
                        e["actions"][name]["endTime"] = json!(now);
                        failure = Some(format!("Action {name} failed: {message}"));
                        break;
                    }
                }
            }
            // A running action lasts its duration, and then is undone where it says so.
            let id = text(&action["actionId"]);
            let lasting = match id {
                "aws:fis:wait" => action["parameters"]["duration"].as_str(),
                _ => action["parameters"]["startInstancesAfterDuration"].as_str(),
            };
            let started = e["actions"][name]["startTime"].as_f64().unwrap_or(now);
            let over = lasting
                .and_then(seconds)
                .is_none_or(|s| now - started >= s as f64);
            if !over && halt.is_none() {
                continue;
            }
            if id == "aws:ec2:stop-instances" && lasting.is_some() {
                let target = text(&action["targets"]["Instances"]);
                let arns = e["targets"][target]["resourceArns"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let call = Self::instances(&arns, "StartInstances");
                if let Err(err) = self.call(place, &e, call).await {
                    let (code, message) = error_text(&err);
                    Self::set_action(&mut e, name, "failed", &format!("{code}: {message}"));
                    failure = Some(format!("Action {name} failed: {message}"));
                    break;
                }
            }
            match &halt {
                Some(_) if !over => {
                    Self::set_action(&mut e, name, "stopped", "The experiment ended.")
                }
                _ => Self::set_action(&mut e, name, "completed", "Action was completed."),
            }
            e["actions"][name]["endTime"] = json!(now);
        }
        let done = names
            .iter()
            .all(|n| finished(&e["actions"][n]["state"]["status"]));
        let end = match (failure, halt) {
            (Some(reason), _) => {
                for name in &names {
                    if !finished(&e["actions"][name]["state"]["status"]) {
                        Self::set_action(&mut e, name, "cancelled", "Another action failed.");
                    }
                }
                Some(("failed", reason))
            }
            (None, Some(halt)) => Some((halt.0, halt.1)),
            (None, None) if done => Some(("completed", "Experiment completed.".to_string())),
            (None, None) => None,
        };
        let _guard = self.lock();
        // StopExperiment may have come while the services were called.
        let asked = self
            .experiments
            .get(&place.sb, key)
            .is_some_and(|c| c["state"]["status"] == "stopping");
        match &end {
            Some((status, reason)) => {
                e["state"] = json!({"status": status, "reason": reason});
                e["endTime"] = json!(self.now());
            }
            None if asked => {
                e["state"] = json!({"status": "stopping", "reason": "Experiment is stopping."})
            }
            None => e["state"] = json!({"status": "running", "reason": "Experiment is running."}),
        }
        let _ = self.experiments.put(&place.sb, key, &e);
        end.is_none()
    }

    async fn run(&self, place: &Place, key: &str) {
        while self.step(place, key).await {
            tokio::time::sleep(TICK).await;
        }
    }

    fn experiment(&self, place: &Place, id: &str) -> Result<(String, Value), CloudError> {
        let key = place.key(id);
        let mut e = match self.experiments.get(&place.sb, &key) {
            Some(e) if !id.is_empty() => e,
            _ => return Err(missing("Experiment", id)),
        };
        let live = format!("{}/{key}", place.sb.0);
        let running = self
            .live
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&live);
        // Restored state holds an experiment that nothing runs.
        if !running && !finished(&e["state"]["status"]) {
            e["state"] =
                json!({"status": "failed", "reason": "MCLE restarted during the experiment."});
            self.experiments.put(&place.sb, &key, &e)?;
        }
        Ok((key, e))
    }

    pub(crate) fn get_experiment(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (_, e) = self.experiment(place, input.param("id").unwrap_or_default())?;
        Ok(json!({ "experiment": public(&e) }))
    }

    pub(crate) fn stop_experiment(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, mut e) = self.experiment(place, input.param("id").unwrap_or_default())?;
        if finished(&e["state"]["status"]) {
            return Err(conflict("The experiment has already ended"));
        }
        e["state"] = json!({"status": "stopping", "reason": "Experiment is stopping."});
        self.experiments.put(&place.sb, &key, &e)?;
        Ok(json!({ "experiment": public(&e) }))
    }
}
