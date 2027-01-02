//! Issuing, importing, fetching and revoking certificates.

use crate::issue::{self, Order, Signer, Template};
use crate::{error, invalid_args, invalid_state, malformed, missing, text, Pca, Place};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use mcle_engine_pki::x509::{self, Certificate};
use mcle_sdk::CloudError;
use serde_json::{json, Value};
use time::{Duration, Month, OffsetDateTime};

const REASONS: [&str; 7] = [
    "UNSPECIFIED",
    "KEY_COMPROMISE",
    "CERTIFICATE_AUTHORITY_COMPROMISE",
    "AFFILIATION_CHANGED",
    "SUPERSEDED",
    "CESSATION_OF_OPERATION",
    "PRIVILEGE_WITHDRAWN",
];

/// The longest a certificate of a short-lived authority lasts.
const SHORT_LIVED: Duration = Duration::days(7);

fn hex(bytes: &[u8], separator: &str) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(separator)
}

/// A blob of PEM text, as the API carries it.
fn pem_blob(v: &Value, what: &str) -> Result<String, CloudError> {
    STANDARD
        .decode(text(v))
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid_args(format!("{what} is required as PEM")))
}

fn certificates(pem: &str) -> Result<Vec<Certificate>, CloudError> {
    let bad = || {
        error(
            "MalformedCertificateException",
            "The certificate or its chain cannot be read",
        )
    };
    x509::blocks(pem, &["CERTIFICATE"])
        .ok_or_else(bad)?
        .iter()
        .map(|der| x509::certificate(der).ok_or_else(bad))
        .collect()
}

fn add_months(from: OffsetDateTime, months: i64) -> Option<OffsetDateTime> {
    let index = i64::from(from.year()) * 12 + i64::from(u8::from(from.month())) - 1 + months;
    let year = i32::try_from(index.div_euclid(12)).ok()?;
    let month = Month::try_from(u8::try_from(index.rem_euclid(12) + 1).ok()?).ok()?;
    let day = from.day().min(month.length(year));
    let date = time::Date::from_calendar_date(year, month, day).ok()?;
    Some(from.replace_date(date))
}

/// The moment a `Validity` of `type` and `value` names, counted from `now`.
fn moment(v: &Value, now: OffsetDateTime) -> Result<OffsetDateTime, CloudError> {
    let bad = || invalid_args("Invalid validity");
    let value = v["Value"].as_i64().filter(|n| *n > 0).ok_or_else(bad)?;
    let bounded = value.min(1_000_000);
    match text(&v["Type"]) {
        "DAYS" => now.checked_add(Duration::days(bounded)),
        "MONTHS" => add_months(now, bounded),
        "YEARS" => add_months(now, bounded * 12),
        "ABSOLUTE" => OffsetDateTime::from_unix_timestamp(value).ok(),
        "END_DATE" => {
            let digits = value.to_string();
            match digits.len() {
                // YYMMDDHHMMSS.
                12 => x509::timestamp(&format!("20{digits}")),
                _ => x509::timestamp(&digits),
            }
        }
        _ => None,
    }
    .filter(|t| t.year() <= 9999)
    .ok_or_else(bad)
}

impl Pca {
    pub(crate) fn csr(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let (_, a) = self.live(place, &b["CertificateAuthorityArn"])?;
        Ok(json!({"Csr": a["_csr"]}))
    }

    pub(crate) fn authority_certificate(
        &self,
        place: &Place,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let (_, a) = self.live(place, &b["CertificateAuthorityArn"])?;
        if a["_certificate"].is_null() {
            return Err(invalid_state(
                "The certificate authority has no certificate",
            ));
        }
        let mut out = json!({"Certificate": a["_certificate"]});
        if !a["_chain"].is_null() {
            out["CertificateChain"] = a["_chain"].clone();
        }
        Ok(out)
    }

    pub(crate) fn import(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let pem = pem_blob(&b["Certificate"], "Certificate")?;
        let chain_pem = match b["CertificateChain"].is_null() {
            true => None,
            false => Some(pem_blob(&b["CertificateChain"], "CertificateChain")?),
        };
        let _guard = self.lock();
        let (key, mut a) = self.live(place, &b["CertificateAuthorityArn"])?;
        let csr = x509::blocks(text(&a["_csr"]), &["CERTIFICATE REQUEST"])
            .and_then(|b| x509::request(b.first()?))
            .ok_or_else(|| CloudError::internal("the authority's request cannot be read"))?;
        let own = certificates(&pem)?;
        let [certificate] = own.as_slice() else {
            return Err(invalid_args("Certificate holds exactly one certificate"));
        };
        let mismatch = |why: &str| error("CertificateMismatchException", why);
        if certificate.key.bits != csr.key.bits {
            return Err(mismatch("The certificate is not for this authority's key"));
        }
        if certificate.authority.is_none() {
            return Err(mismatch("The certificate is not a CA certificate"));
        }
        let chain = match &chain_pem {
            Some(pem) => certificates(pem)?,
            None => Vec::new(),
        };
        let root = a["Type"] == "ROOT";
        match (root, chain.is_empty()) {
            (true, false) => return Err(invalid_args("A root certificate has no chain")),
            (false, true) => return Err(invalid_args("A subordinate certificate needs its chain")),
            _ => {}
        }
        // Each certificate is signed by the next; the last by itself.
        let all: Vec<&Certificate> = std::iter::once(certificate).chain(&chain).collect();
        for (i, c) in all.iter().enumerate() {
            let issuer = all.get(i + 1).unwrap_or(c);
            if !c.signed_by(&issuer.key) {
                return Err(mismatch("The certificate chain does not verify"));
            }
        }
        a["_certificate"] = json!(pem);
        if let Some(chain) = chain_pem {
            a["_chain"] = json!(chain);
        }
        a["Serial"] = json!(hex(&certificate.serial, ":"));
        a["NotBefore"] = json!(certificate.not_before.unix_timestamp());
        a["NotAfter"] = json!(certificate.not_after.unix_timestamp());
        a["Status"] = json!("ACTIVE");
        a["LastStateChangeAt"] = json!(self.now());
        self.authorities.put(&place.sb, &key, &a)?;
        Ok(json!({}))
    }

    pub(crate) fn issue_certificate(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        if !b["ApiPassthrough"].is_null() {
            return Err(invalid_args("MCLE does not support ApiPassthrough"));
        }
        let template = Template::parse(text(&b["TemplateArn"]))?;
        let pem = pem_blob(&b["Csr"], "Csr")?;
        let request = x509::blocks(&pem, &["CERTIFICATE REQUEST", "NEW CERTIFICATE REQUEST"])
            .and_then(|b| x509::request(b.first()?))
            .ok_or_else(|| {
                malformed("The certificate signing request cannot be read or verified")
            })?;
        let now = self.host.clock.now();
        let now = now.replace_nanosecond(0).unwrap_or(now);
        let not_before = match b["ValidityNotBefore"].is_null() {
            true => now - Duration::hours(1),
            false => moment(&b["ValidityNotBefore"], now)?,
        };
        let not_after = moment(&b["Validity"], now)?;
        if not_after <= not_before || not_after <= now {
            return Err(invalid_args("The certificate would never be valid"));
        }

        let _guard = self.lock();
        let (key, a) = self.live(place, &b["CertificateAuthorityArn"])?;
        let token = text(&b["IdempotencyToken"]);
        let prefix = format!("{key}/");
        let existing = self
            .issued
            .list(&place.sb, &prefix)
            .into_iter()
            .find(|(_, c)| !token.is_empty() && c["token"] == token && c["csr"] == pem.as_str());
        if let Some((_, c)) = existing {
            return Ok(json!({"CertificateArn": c["arn"]}));
        }
        let config = &a["CertificateAuthorityConfiguration"];
        let (_, key_type) = issue::key_algorithm(text(&config["KeyAlgorithm"]))?;
        let signing = issue::signature(text(&b["SigningAlgorithm"]), key_type)?;
        let subject = issue::subject_attributes(&config["Subject"])?;
        // A pending root signs its own certificate, and nothing else.
        let own_root = a["Status"] == "PENDING_CERTIFICATE" && a["Type"] == "ROOT";
        let chain = if own_root {
            let csr = x509::blocks(text(&a["_csr"]), &["CERTIFICATE REQUEST"])
                .and_then(|b| x509::request(b.first()?))
                .ok_or_else(|| CloudError::internal("the authority's request cannot be read"))?;
            if template != Template::Root || csr.key.bits != request.key.bits {
                return Err(invalid_state(
                    "A pending root can only issue its own RootCACertificate",
                ));
            }
            String::new()
        } else {
            if a["Status"] != "ACTIVE" {
                return Err(invalid_state("The certificate authority is not ACTIVE"));
            }
            if template == Template::Root {
                return Err(invalid_args(
                    "RootCACertificate is only for a root's own certificate",
                ));
            }
            let pem = text(&a["_certificate"]);
            let own = certificates(pem)?;
            let own = own
                .first()
                .ok_or_else(|| CloudError::internal("the authority has no certificate"))?;
            if not_after > own.not_after {
                return Err(invalid_args(
                    "The certificate would outlive the certificate authority",
                ));
            }
            if let (Template::Subordinate(wanted), Some(Some(allowed))) = (template, own.authority)
            {
                if wanted >= allowed {
                    return Err(invalid_args(
                        "The authority's path length does not allow this subordinate",
                    ));
                }
            }
            format!("{}\n{}", pem.trim_end(), text(&a["_chain"]))
        };
        if a["UsageMode"] == "SHORT_LIVED_CERTIFICATE"
            && matches!(
                template,
                Template::EndEntity | Template::ServerAuth | Template::ClientAuth
            )
            && not_after - now > SHORT_LIVED
        {
            return Err(invalid_args(
                "A short-lived authority issues certificates of at most 7 days",
            ));
        }

        let mut serial = self.host.ids.uuid().into_bytes();
        // A positive number of 16 octets.
        serial[0] = (serial[0] & 0x3f) | 0x40;
        // The issuer is named as its certificate names it.
        let named = match own_root {
            true => None,
            false => certificates(text(&a["_certificate"]))?.into_iter().next(),
        };
        let certificate = issue::issue(
            &Order {
                request: &request,
                template,
                not_before,
                not_after,
                serial: &serial,
            },
            &Signer {
                subject: named.as_ref().map_or(&subject, |c| &c.subject),
                key_pem: text(&a["_key"]),
                algorithm: signing,
                key_id: named.as_ref().and_then(|c| c.subject_key_id.as_deref()),
            },
        )?;
        let serial = hex(&serial, "");
        let arn = format!("{}/certificate/{serial}", text(&a["Arn"]));
        let record = json!({
            "arn": arn, "certificate": certificate, "chain": chain.trim(),
            "token": token, "csr": pem,
        });
        self.issued
            .put(&place.sb, &format!("{prefix}{serial}"), &record)?;
        Ok(json!({ "CertificateArn": arn }))
    }

    pub(crate) fn get_certificate(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let (key, a) = self.live(place, &b["CertificateAuthorityArn"])?;
        let arn = text(&b["CertificateArn"]);
        let record = arn
            .strip_prefix(&format!("{}/certificate/", text(&a["Arn"])))
            .and_then(|serial| self.issued.get(&place.sb, &format!("{key}/{serial}")))
            .ok_or_else(|| missing(format!("Could not find {arn}")))?;
        let mut out = json!({"Certificate": record["certificate"]});
        if !text(&record["chain"]).is_empty() {
            out["CertificateChain"] = record["chain"].clone();
        }
        Ok(out)
    }

    pub(crate) fn revoke(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let reason = text(&b["RevocationReason"]);
        if !REASONS.contains(&reason) {
            return Err(invalid_args("Invalid RevocationReason"));
        }
        let serial = text(&b["CertificateSerial"])
            .replace(':', "")
            .to_ascii_lowercase();
        let _guard = self.lock();
        let (key, _) = self.live(place, &b["CertificateAuthorityArn"])?;
        let key = format!("{key}/{serial}");
        let Some(mut record) = self.issued.get(&place.sb, &key) else {
            return Err(missing(format!("No certificate has the serial {serial}")));
        };
        if !record["revoked"].is_null() {
            return Err(error(
                "RequestAlreadyProcessedException",
                "The certificate is already revoked",
            ));
        }
        record["revoked"] = json!({"at": self.now(), "reason": reason});
        self.issued.put(&place.sb, &key, &record)?;
        Ok(json!({}))
    }
}
