//! CA certificates and the registration code that proves their keys are held.

use crate::certs::{id_of, STATUSES};
use crate::common::{all, compact, conflict, exists, invalid, load, missing, page, save, Req, R};
use crate::Iot;
use mcle_engine_pki::x509::{self, Certificate};
use mcle_sdk::CloudError;
use serde_json::{json, Value};

const MODES: [&str; 2] = ["DEFAULT", "SNI_ONLY"];

pub(crate) fn bad_certificate(message: &str) -> CloudError {
    CloudError::invalid(message).with_code("CertificateValidationException")
}

fn bad_code(message: &str) -> CloudError {
    CloudError::invalid(message).with_code("RegistrationCodeValidationException")
}

/// The one certificate in `pem`, and its DER.
pub(crate) fn parse(pem: &str) -> R<(Vec<u8>, Certificate)> {
    let unreadable = || bad_certificate("the certificate cannot be read");
    let mut blocks = x509::blocks(pem, &["CERTIFICATE"]).ok_or_else(unreadable)?;
    if blocks.len() != 1 {
        return Err(unreadable());
    }
    let der = blocks.remove(0);
    let certificate = x509::certificate(&der).ok_or_else(unreadable)?;
    Ok((der, certificate))
}

impl Iot {
    pub(crate) fn ca_op(&self, req: &Req, op: &str) -> Option<R<Value>> {
        Some(match op {
            "GetRegistrationCode" => self.registration_code(req),
            "DeleteRegistrationCode" => self.delete_registration_code(req),
            "RegisterCACertificate" => self.register_ca(req),
            "DescribeCACertificate" => self.describe_ca(req),
            "ListCACertificates" => self.list_cas(req),
            "UpdateCACertificate" => self.update_ca(req),
            "DeleteCACertificate" => self.delete_ca(req),
            "ListCertificatesByCA" => self.list_by_ca(req),
            _ => return None,
        })
    }

    fn registration_code(&self, req: &Req) -> R<Value> {
        let code = match load(&self.codes, req, "code", "Registration code") {
            Ok(v) => v,
            Err(_) => {
                let code = json!(self.host.ids.pick_alphabet(64, b"0123456789abcdef"));
                save(&self.codes, req, "code", &code)?;
                code
            }
        };
        Ok(json!({ "registrationCode": code }))
    }

    fn delete_registration_code(&self, req: &Req) -> R<Value> {
        load(&self.codes, req, "code", "Registration code")?;
        self.codes.delete(&req.ctx.sandbox, &req.key("code"));
        Ok(json!({}))
    }

    /// The registration config of a request, checked.
    fn registration_config(req: &Req) -> R<Value> {
        let config = &req.body()["registrationConfig"];
        if let Some(body) = config["templateBody"].as_str() {
            if serde_json::from_str::<serde_json::Map<String, Value>>(body).is_err() {
                return Err(invalid("templateBody is not a JSON document"));
            }
        }
        Ok(config.clone())
    }

    fn register_ca(&self, req: &Req) -> R<Value> {
        let pem = req.required("caCertificate")?;
        let (der, ca) = parse(&pem)?;
        if ca.authority.is_none() {
            return Err(bad_certificate("the certificate is not a CA certificate"));
        }
        let now = self.host.clock.now();
        if ca.not_after < now || ca.not_before > now {
            return Err(bad_certificate("the certificate is not valid at this time"));
        }
        let mode = req.body()["certificateMode"].as_str().unwrap_or("DEFAULT");
        if !MODES.contains(&mode) {
            return Err(invalid("certificateMode must be DEFAULT or SNI_ONLY"));
        }
        let verification = req.body()["verificationCertificate"].as_str();
        if mode == "DEFAULT" {
            let pem = verification
                .ok_or_else(|| bad_code("a verificationCertificate is required in DEFAULT mode"))?;
            let (_, proof) = parse(pem)?;
            if !proof.signed_by(&ca.key) {
                return Err(bad_certificate(
                    "the verification certificate is not signed by the CA certificate",
                ));
            }
            let code = load(&self.codes, req, "code", "Registration code").ok();
            let named = proof.subject.iter().any(|a| {
                a.oid == [0x55, 4, 3]
                    && Some(a.value.as_str()) == code.as_ref().and_then(Value::as_str)
            });
            if !named {
                return Err(bad_code(
                    "the verification certificate's common name is not the registration code",
                ));
            }
        } else if verification.is_some() {
            return Err(invalid("SNI_ONLY mode takes no verificationCertificate"));
        }
        let id = id_of(&der);
        if self.cas.get(&req.ctx.sandbox, &req.key(&id)).is_some() {
            return Err(exists("the CA certificate is already registered"));
        }
        let arn = req.arn(&format!("cacert/{id}"));
        let config = Self::registration_config(req)?;
        self.set_tags(req, &arn, &req.body()["tags"])?;
        let record = json!({
            "pem": pem,
            "status": if req.flag("setAsActive") { "ACTIVE" } else { "INACTIVE" },
            "autoRegistration": if req.flag("allowAutoRegistration") { "ENABLE" } else { "DISABLE" },
            "mode": mode,
            "registrationConfig": config,
            "notBefore": ca.not_before.unix_timestamp(),
            "notAfter": ca.not_after.unix_timestamp(),
            "generation": self.host.ids.uuid(),
            "version": 1,
            "created": self.now(),
            "modified": self.now(),
        });
        save(&self.cas, req, &id, &record)?;
        Ok(json!({ "certificateArn": arn, "certificateId": id }))
    }

    fn describe_ca(&self, req: &Req) -> R<Value> {
        let id = req.required("certificateId")?;
        let c = load(&self.cas, req, &id, "CA certificate")?;
        let mut out = json!({
            "certificateDescription": {
                "certificateArn": req.arn(&format!("cacert/{id}")),
                "certificateId": id,
                "status": c["status"],
                "certificatePem": c["pem"],
                "ownedBy": req.account,
                "creationDate": c["created"],
                "lastModifiedDate": c["modified"],
                "autoRegistrationStatus": c["autoRegistration"],
                "customerVersion": c["version"],
                "generationId": c["generation"],
                "validity": { "notBefore": c["notBefore"], "notAfter": c["notAfter"] },
                "certificateMode": c["mode"],
            }
        });
        if !c["registrationConfig"].is_null() {
            out["registrationConfig"] = c["registrationConfig"].clone();
        }
        Ok(out)
    }

    fn list_cas(&self, req: &Req) -> R<Value> {
        let template = req.arg("templateName");
        let mut found: Vec<(String, Value)> = all(&self.cas, req);
        found.retain(|(_, c)| {
            template
                .as_deref()
                .is_none_or(|t| c["registrationConfig"]["templateName"] == t)
        });
        if req.flag("isAscendingOrder") {
            found.sort_by(|a, b| {
                a.1["created"]
                    .as_f64()
                    .partial_cmp(&b.1["created"].as_f64())
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        let items = found
            .into_iter()
            .map(|(id, c)| {
                compact(json!({
                    "certificateArn": req.arn(&format!("cacert/{id}")),
                    "certificateId": id,
                    "status": c["status"],
                    "creationDate": c["created"],
                }))
            })
            .collect();
        page(req, "certificates", items, true)
    }

    fn update_ca(&self, req: &Req) -> R<Value> {
        let id = req.required("certificateId")?;
        let mut c = load(&self.cas, req, &id, "CA certificate")?;
        if let Some(status) = req.arg("newStatus") {
            if !STATUSES[..2].contains(&status.as_str()) {
                return Err(invalid("newStatus must be ACTIVE or INACTIVE"));
            }
            c["status"] = json!(status);
        }
        if let Some(auto) = req.arg("newAutoRegistrationStatus") {
            if !["ENABLE", "DISABLE"].contains(&auto.as_str()) {
                return Err(invalid(
                    "newAutoRegistrationStatus must be ENABLE or DISABLE",
                ));
            }
            c["autoRegistration"] = json!(auto);
        }
        let config = Self::registration_config(req)?;
        if !config.is_null() {
            c["registrationConfig"] = config;
        }
        if req.flag("removeAutoRegistration") {
            c["autoRegistration"] = json!("DISABLE");
            c["registrationConfig"] = Value::Null;
        }
        c["version"] = json!(c["version"].as_u64().unwrap_or(1) + 1);
        c["modified"] = json!(self.now());
        save(&self.cas, req, &id, &c)?;
        Ok(json!({}))
    }

    fn delete_ca(&self, req: &Req) -> R<Value> {
        let id = req.required("certificateId")?;
        let c = load(&self.cas, req, &id, "CA certificate")?;
        if c["status"] == "ACTIVE" {
            return Err(conflict(
                "CertificateStateException",
                "an ACTIVE CA certificate cannot be deleted; deactivate it first",
            ));
        }
        self.drop_tags(req, &req.arn(&format!("cacert/{id}")));
        self.cas.delete(&req.ctx.sandbox, &req.key(&id));
        Ok(json!({}))
    }

    /// The id of the registered CA that signed `certificate`, which `pem` names if given.
    pub(crate) fn signing_ca(
        &self,
        req: &Req,
        certificate: &Certificate,
        pem: Option<&str>,
    ) -> R<String> {
        let named = pem.map(parse).transpose()?.map(|(der, _)| id_of(&der));
        if let Some(id) = &named {
            if self.cas.get(&req.ctx.sandbox, &req.key(id)).is_none() {
                return Err(bad_certificate("the CA certificate is not registered"));
            }
        }
        all(&self.cas, req)
            .into_iter()
            .filter(|(id, _)| named.as_ref().is_none_or(|n| n == id))
            .find(|(_, c)| {
                parse(c["pem"].as_str().unwrap_or_default())
                    .is_ok_and(|(_, ca)| certificate.signed_by(&ca.key))
            })
            .map(|(id, _)| id)
            .ok_or_else(|| bad_certificate("no registered CA certificate signed this certificate"))
    }

    fn list_by_ca(&self, req: &Req) -> R<Value> {
        let ca = req.required("caCertificateId")?;
        if self.cas.get(&req.ctx.sandbox, &req.key(&ca)).is_none() {
            return Err(missing(format!("CA certificate {ca} does not exist")));
        }
        let mut items: Vec<Value> = all(&self.certs, req)
            .into_iter()
            .filter(|(_, c)| c["ca"] == ca.as_str())
            .map(|(id, c)| Self::cert_view(req, &id, &c))
            .collect();
        if req.flag("isAscendingOrder") {
            items.sort_by(|a, b| {
                a["creationDate"]
                    .as_f64()
                    .partial_cmp(&b["creationDate"].as_f64())
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        page(req, "certificates", items, true)
    }
}
