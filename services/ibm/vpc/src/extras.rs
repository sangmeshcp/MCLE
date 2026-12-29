//! Snapshots, flow log collectors, instance templates and volume attachments made after the
//! instance.

use crate::{invalid, view, Kind, Req, Vpc, INSTANCE, SNAPSHOT, SUBNET, VOLUME, VPC};
use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::{self, conflict};
use mcle_sdk::{CloudError, OpOutput};
use serde_json::{json, Map, Value};

impl Vpc {
    pub(crate) fn create_snapshot(
        &self,
        r: &Req,
        mut body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        if body.contains_key("source_snapshot") {
            return Err(invalid("MCLE does not copy snapshots between regions"));
        }
        let source = body
            .remove("source_volume")
            .ok_or_else(|| invalid("source_volume is required"))?;
        let volume = self.resolve(r, &VOLUME, &source)?;
        let bootable = !volume["source_image"].is_null();
        let mut v = self.skeleton(r, &SNAPSHOT, body, None)?;
        for (k, x) in [
            ("source_volume", self.reference(&volume)),
            ("size", volume["capacity"].clone()),
            ("minimum_capacity", volume["capacity"].clone()),
            ("bootable", json!(bootable)),
            ("deletable", json!(true)),
            ("encryption", json!("provider_managed")),
            ("lifecycle_state", json!("stable")),
            ("captured_at", json!(self.records.now())),
            ("clones", json!([])),
            ("copies", json!([])),
            ("user_tags", json!([])),
            ("service_tags", json!([])),
        ] {
            v.insert(k.into(), x);
        }
        if bootable {
            v.insert(
                "operating_system".into(),
                volume["operating_system"].clone(),
            );
            v.insert("source_image".into(), volume["source_image"].clone());
        }
        let v = Value::Object(v);
        self.put(r, &SNAPSHOT, &v)?;
        Ok(v)
    }

    pub(crate) fn create_flow_log(
        &self,
        r: &Req,
        mut body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        let bucket = body["storage_bucket"]["name"]
            .as_str()
            .ok_or_else(|| invalid("storage_bucket.name is required"))?
            .to_string();
        let target = body
            .remove("target")
            .ok_or_else(|| invalid("target is required"))?;
        let id = crate::id_of(&target).ok_or_else(|| invalid("target is required"))?;
        let (found, vpc) = [&VPC, &SUBNET, &INSTANCE]
            .into_iter()
            .find_map(|k: &Kind| {
                let v = self.find(r, k, id)?;
                let vpc = if k.noun == VPC.noun {
                    self.reference(&v)
                } else {
                    v["vpc"].clone()
                };
                Some((v, vpc))
            })
            .ok_or_else(|| not_found("Flow log target", id))?;
        let active = body.get("active").and_then(Value::as_bool).unwrap_or(true);
        let mut v = self.skeleton(r, &crate::FLOW_LOG, body, None)?;
        for (k, x) in [
            ("target", self.reference(&found)),
            ("vpc", vpc),
            ("storage_bucket", json!({"name": bucket})),
            ("active", json!(active)),
            ("auto_delete", json!(true)),
            ("lifecycle_state", json!("stable")),
        ] {
            v.insert(k.into(), x);
        }
        let v = Value::Object(v);
        self.put(r, &crate::FLOW_LOG, &v)?;
        Ok(v)
    }

    pub(crate) fn create_template(
        &self,
        r: &Req,
        body: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        let source = body.get("source_template");
        let merged = match source {
            Some(s) => self.expand_template(r, s, &body)?,
            None => body,
        };
        for k in ["profile", "zone", "primary_network_interface"] {
            if !merged.contains_key(k) && !merged.contains_key("primary_network_attachment") {
                return Err(invalid(format!("{k} is required")));
            }
        }
        let mut merged = merged;
        if let Some(nic) = merged
            .get_mut("primary_network_interface")
            .and_then(Value::as_object_mut)
        {
            nic.entry("name").or_insert(json!("eth0"));
        }
        let v = Value::Object(self.skeleton(r, &crate::TEMPLATE, merged, None)?);
        self.put(r, &crate::TEMPLATE, &v)?;
        Ok(v)
    }

    /// The instance prototype a template holds, with `body`'s own fields over it.
    pub(crate) fn expand_template(
        &self,
        r: &Req,
        source: &Value,
        body: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CloudError> {
        let template = self.resolve(r, &crate::TEMPLATE, source)?;
        let mut out = template.as_object().cloned().unwrap_or_default();
        out.retain(|k, _| {
            !k.starts_with('_')
                && !matches!(
                    k.as_str(),
                    "id" | "crn" | "href" | "name" | "created_at" | "resource_type"
                )
        });
        for (k, v) in body {
            if k != "source_template" {
                out.insert(k.clone(), v.clone());
            }
        }
        Ok(out)
    }

    pub(crate) fn change_attachment(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let iid = r.param("instance_id").to_string();
        let instance = self.get(r, &INSTANCE, &iid)?;
        let mut list = instance["volume_attachments"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let body = &r.input.body;
        let id = r.param("id");
        let out = if op.starts_with("create") {
            let volume = match body["volume"].get("id").or(body["volume"].get("crn")) {
                Some(_) => self.resolve(r, &VOLUME, &body["volume"])?,
                None => {
                    let mut b = body["volume"]
                        .as_object()
                        .cloned()
                        .ok_or_else(|| invalid("volume is required"))?;
                    b.insert("zone".into(), json!({"name": instance["zone"]["name"]}));
                    self.create_volume(r, b)?
                }
            };
            if volume["zone"]["name"] != instance["zone"]["name"] {
                return Err(conflict("The volume is not in the instance's zone")
                    .with_code("volume_zone_mismatch"));
            }
            let delete = body["delete_volume_on_instance_delete"] == true;
            let a = self.attach(
                r,
                &volume,
                &self.reference(&instance),
                "data",
                delete,
                body["name"].as_str(),
            )?;
            list.push(a.clone());
            OpOutput::json_status(201, a)
        } else {
            let i = list
                .iter()
                .position(|a| a["id"] == id)
                .ok_or_else(|| not_found("Volume attachment", id))?;
            if op.starts_with("delete") {
                if list[i]["type"] == "boot" {
                    return Err(conflict("The boot volume cannot be detached")
                        .with_code("volume_attachment_boot"));
                }
                let vid = list[i]["volume"]["id"].as_str().unwrap_or_default();
                self.records.modify(r.ctx, &VOLUME.store, vid, |x| {
                    x["attachment_state"] = json!("unattached");
                    x["active"] = json!(false);
                    x["volume_attachments"] = json!([]);
                    Ok(())
                })?;
                list.remove(i);
                OpOutput::empty(204)
            } else {
                for k in ["name", "delete_volume_on_instance_delete"] {
                    if let Some(x) = body.get(k).filter(|x| !x.is_null()) {
                        list[i][k] = x.clone();
                    }
                }
                OpOutput::json(view(&list[i]))
            }
        };
        let volumes: Vec<Value> = list.iter().map(|a| a["volume"]["id"].clone()).collect();
        self.records.modify(r.ctx, &INSTANCE.store, &iid, |v| {
            records::merge(v, &json!({"volume_attachments": list, "_volumes": volumes}));
            Ok(())
        })?;
        Ok(out)
    }
}
