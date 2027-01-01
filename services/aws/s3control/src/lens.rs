//! Storage Lens configurations. MCLE keeps them; it computes no metrics.

use crate::{el, invalid, list, not_found, opt_el, xml, xml_document, Control, NS};
use mcle_sdk::{CloudError, OpInput, OpOutput};
use serde_json::{json, Value};

/// The `StorageLensConfiguration` element of the request, as sent.
fn element(raw: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(raw);
    let start = ["<StorageLensConfiguration>", "<StorageLensConfiguration "]
        .iter()
        .filter_map(|tag| text.find(tag))
        .min()?;
    let end = "</StorageLensConfiguration>";
    let stop = text.rfind(end)? + end.len();
    let element = &text[start..stop];
    let open = element.find('>')?;
    Some(element[open + 1..element.len() - end.len()].to_string())
}

fn truth(v: &Value) -> bool {
    *v == Value::Bool(true) || v == "true"
}

fn tags_xml(tags: &Value) -> String {
    let items: String = tags
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            format!(
                "<Tag>{}{}</Tag>",
                opt_el("Key", &t["Key"]),
                opt_el("Value", &t["Value"])
            )
        })
        .collect();
    format!("<Tags>{items}</Tags>")
}

impl Control<'_> {
    fn lens_key(&self, id: &str) -> String {
        format!("{}/{id}", self.account)
    }

    fn lens_record(&self, id: &str) -> Result<Value, CloudError> {
        self.lens.get(&self.sb, &self.lens_key(id)).ok_or_else(|| {
            not_found(
                "NoSuchConfiguration",
                "The specified configuration does not exist",
            )
        })
    }

    pub(crate) fn storage_lens(&self, op: &str, input: &OpInput) -> Result<OpOutput, CloudError> {
        let id = input.param("ConfigId").unwrap_or_default();
        match op {
            "PutStorageLensConfiguration" => {
                let root = input
                    .body
                    .get("PutStorageLensConfigurationRequest")
                    .unwrap_or(&input.body);
                let config = &root["StorageLensConfiguration"];
                let valid_id = (1..=64).contains(&id.len())
                    && id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
                if !valid_id || config["Id"] != id {
                    return Err(invalid(
                        "InvalidRequest",
                        "The configuration's Id must match the request's ConfigId",
                    ));
                }
                if config.get("AccountLevel").is_none() || config.get("IsEnabled").is_none() {
                    return Err(invalid(
                        "MalformedXML",
                        "AccountLevel and IsEnabled are required",
                    ));
                }
                if config.get("DataExport").is_some()
                    || config.get("ExpandedPrefixesDataExport").is_some()
                {
                    return Err(invalid(
                        "NotImplemented",
                        "MCLE computes no Storage Lens metrics, so it cannot export them",
                    ));
                }
                let document = element(&input.raw).ok_or_else(|| {
                    invalid("MalformedXML", "StorageLensConfiguration is required")
                })?;
                let previous = self.lens.get(&self.sb, &self.lens_key(id));
                let tags = match root.get("Tags") {
                    Some(t) => json!(list(Some(t), "Tag")),
                    None => previous.map_or(json!([]), |p| p["Tags"].clone()),
                };
                let record = json!({
                    "Id": id,
                    "Arn": format!("arn:aws:s3:{}:{}:storage-lens/{id}", self.region, self.account),
                    "HomeRegion": self.region,
                    "IsEnabled": truth(&config["IsEnabled"]),
                    "Document": document,
                    "Tags": tags,
                });
                self.lens.put(&self.sb, &self.lens_key(id), &record)?;
                Ok(OpOutput::empty(200))
            }
            "GetStorageLensConfiguration" => {
                let r = self.lens_record(id)?;
                let document = r["Document"].as_str().unwrap_or_default();
                let arn = match document.contains("<StorageLensArn>") {
                    true => String::new(),
                    false => opt_el("StorageLensArn", &r["Arn"]),
                };
                Ok(xml_document(format!(
                    "<StorageLensConfiguration xmlns=\"{NS}\">{document}{arn}</StorageLensConfiguration>"
                )))
            }
            "DeleteStorageLensConfiguration" => {
                self.lens_record(id)?;
                self.lens.delete(&self.sb, &self.lens_key(id));
                Ok(OpOutput::empty(204))
            }
            "ListStorageLensConfigurations" => {
                let all = self.lens.list(&self.sb, &format!("{}/", self.account));
                let (page, next) = self.page(all, input)?;
                let items: String = page
                    .iter()
                    .map(|r| {
                        format!(
                            "<StorageLensConfiguration>{}{}{}{}</StorageLensConfiguration>",
                            opt_el("Id", &r["Id"]),
                            opt_el("StorageLensArn", &r["Arn"]),
                            opt_el("HomeRegion", &r["HomeRegion"]),
                            el("IsEnabled", &truth(&r["IsEnabled"]).to_string())
                        )
                    })
                    .collect();
                Ok(xml(
                    "ListStorageLensConfigurationsResult",
                    format!("{items}{next}"),
                ))
            }
            "GetStorageLensConfigurationTagging" => {
                let r = self.lens_record(id)?;
                Ok(xml(
                    "GetStorageLensConfigurationTaggingResult",
                    tags_xml(&r["Tags"]),
                ))
            }
            "PutStorageLensConfigurationTagging" | "DeleteStorageLensConfigurationTagging" => {
                let mut r = self.lens_record(id)?;
                let root = input
                    .body
                    .get("PutStorageLensConfigurationTaggingRequest")
                    .unwrap_or(&input.body);
                let tags = list(root.get("Tags"), "Tag");
                if tags.len() > 50 {
                    return Err(invalid("TooManyTags", "At most 50 tags are allowed"));
                }
                r["Tags"] = json!(tags);
                self.lens.put(&self.sb, &self.lens_key(id), &r)?;
                Ok(OpOutput::empty(200))
            }
            _ => Err(CloudError::internal(op)),
        }
    }
}
