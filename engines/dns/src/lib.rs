#![forbid(unsafe_code)]
//! DNS zones and record sets shared by every cloud's DNS service. Facades publish each zone
//! they hold (under a key of their choosing) with its record sets in presentation format
//! (`10 mail.example.com.`, `"v=spf1 -all"`); the DNS server resolves queries against all of
//! them.

use mcle_sdk::{CloudError, Host, SandboxId, Store};
use serde::{Deserialize, Serialize};

const NS: &str = "dns-zones";
const MAX_CNAME_CHAIN: usize = 8;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecordSet {
    /// Absolute, lower case, with the trailing dot.
    pub name: String,
    /// `A`, `AAAA`, `CNAME`, `MX`, `TXT`, ...
    pub rtype: String,
    pub ttl: u32,
    /// Presentation-format record data, one entry per record.
    pub values: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Zone {
    pub name: String,
    pub private: bool,
    pub records: Vec<RecordSet>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Lookup {
    /// No zone holds the name.
    Refused,
    /// The name does not exist; carries the zone's SOA.
    NxDomain(RecordSet),
    /// The answer chain (CNAMEs first), possibly empty when the name exists without the type.
    Answer(Vec<RecordSet>, RecordSet),
}

/// `Example.COM` → `example.com.`
pub fn fqdn(name: &str) -> String {
    let n = name.trim().to_ascii_lowercase();
    if n.ends_with('.') {
        n
    } else {
        format!("{n}.")
    }
}

fn within(name: &str, zone: &str) -> bool {
    name == zone || zone == "." || name.ends_with(&format!(".{zone}"))
}

fn soa(zone: &Zone) -> RecordSet {
    zone.records
        .iter()
        .find(|r| r.rtype == "SOA" && r.name == zone.name)
        .cloned()
        .unwrap_or_else(|| RecordSet {
            name: zone.name.clone(),
            rtype: "SOA".into(),
            ttl: 300,
            values: vec![format!(
                "ns1.mcle.local. hostmaster.{} 1 7200 900 1209600 300",
                zone.name
            )],
        })
}

#[derive(Clone)]
pub struct DnsEngine {
    zones: Store<Zone>,
}

impl DnsEngine {
    pub fn new(host: &Host) -> Self {
        DnsEngine {
            zones: Store::new(host.state.clone(), NS),
        }
    }

    /// Publishes (or replaces) a zone. `key` identifies it to its facade (`aws/<zone id>`).
    pub fn put_zone(
        &self,
        sb: &SandboxId,
        key: &str,
        name: &str,
        private: bool,
        records: Vec<RecordSet>,
    ) -> Result<(), CloudError> {
        let zone = Zone {
            name: fqdn(name),
            private,
            records: records
                .into_iter()
                .map(|r| RecordSet {
                    name: fqdn(&r.name),
                    rtype: r.rtype.to_ascii_uppercase(),
                    ..r
                })
                .collect(),
        };
        self.zones.put(sb, key, &zone)
    }

    pub fn delete_zone(&self, sb: &SandboxId, key: &str) {
        self.zones.delete(sb, key);
    }

    pub fn zones(&self, sb: &SandboxId) -> Vec<(String, Zone)> {
        self.zones.list(sb, "")
    }

    /// The zones that hold `name` most specifically (several when clouds share a zone name).
    fn closest(&self, sb: &SandboxId, name: &str) -> Vec<Zone> {
        let mut best: Vec<Zone> = vec![];
        for (_, z) in self.zones.list(sb, "") {
            if !within(name, &z.name) {
                continue;
            }
            match best.first().map(|b| b.name.len()) {
                Some(l) if l > z.name.len() => {}
                Some(l) if l == z.name.len() => best.push(z),
                _ => best = vec![z],
            }
        }
        best
    }

    pub fn resolve(&self, sb: &SandboxId, qname: &str, qtype: &str) -> Lookup {
        let mut chain: Vec<RecordSet> = vec![];
        let mut name = fqdn(qname);
        let qtype = qtype.to_ascii_uppercase();
        for _ in 0..=MAX_CNAME_CHAIN {
            let zones = self.closest(sb, &name);
            let Some(first) = zones.first() else {
                return if chain.is_empty() {
                    Lookup::Refused
                } else {
                    Lookup::Answer(chain, RecordSet::default_soa())
                };
            };
            let soa = soa(first);
            let all: Vec<&RecordSet> = zones.iter().flat_map(|z| &z.records).collect();
            let mut here: Vec<RecordSet> = all
                .iter()
                .filter(|r| r.name == name)
                .map(|r| (*r).clone())
                .collect();
            if here.is_empty() && !all.iter().any(|r| r.name.ends_with(&format!(".{name}"))) {
                // Wildcard at the closest enclosing name.
                let mut parent = name.as_str();
                while let Some((_, rest)) = parent.split_once('.') {
                    if rest.is_empty() || !within(rest, &first.name) {
                        break;
                    }
                    let wild = format!("*.{rest}");
                    let hits: Vec<RecordSet> = all
                        .iter()
                        .filter(|r| r.name == wild)
                        .map(|r| RecordSet {
                            name: name.clone(),
                            ..(*r).clone()
                        })
                        .collect();
                    if !hits.is_empty() || all.iter().any(|r| r.name == rest) {
                        here = hits;
                        break;
                    }
                    parent = rest;
                }
            }
            if here.is_empty() && name == first.name && qtype == "SOA" {
                here.push(soa.clone());
            }
            if here.is_empty()
                && name != first.name
                && !all.iter().any(|r| r.name.ends_with(&format!(".{name}")))
            {
                return if chain.is_empty() {
                    Lookup::NxDomain(soa)
                } else {
                    Lookup::Answer(chain, soa)
                };
            }
            let matching: Vec<RecordSet> = here
                .iter()
                .filter(|r| qtype == "ANY" || r.rtype == qtype)
                .cloned()
                .collect();
            if !matching.is_empty() {
                chain.extend(matching);
                return Lookup::Answer(chain, soa);
            }
            match here.into_iter().find(|r| r.rtype == "CNAME") {
                Some(c) => {
                    let Some(target) = c.values.first().map(|t| fqdn(t)) else {
                        return Lookup::Answer(chain, soa);
                    };
                    if chain.iter().any(|r| r.name == target) {
                        return Lookup::Answer(chain, soa);
                    }
                    chain.push(c);
                    name = target;
                }
                None => return Lookup::Answer(chain, soa),
            }
        }
        Lookup::Answer(chain, RecordSet::default_soa())
    }
}

impl RecordSet {
    pub fn new(name: &str, rtype: &str, ttl: u32, values: Vec<String>) -> Self {
        RecordSet {
            name: fqdn(name),
            rtype: rtype.to_ascii_uppercase(),
            ttl,
            values,
        }
    }

    fn default_soa() -> Self {
        RecordSet::new(
            ".",
            "SOA",
            300,
            vec!["ns1.mcle.local. hostmaster.mcle.local. 1 7200 900 1209600 300".into()],
        )
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn rs(name: &str, t: &str, v: &[&str]) -> RecordSet {
        RecordSet::new(name, t, 60, v.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn resolves_across_zones() {
        let host = mcle_core::build_host(&mcle_core::CoreOptions::default()).unwrap();
        let e = DnsEngine::new(&host);
        let sb = SandboxId::default();
        e.put_zone(
            &sb,
            "aws/Z1",
            "Example.com",
            false,
            vec![
                rs("www.example.com", "A", &["10.0.0.1", "10.0.0.2"]),
                rs("api.example.com", "CNAME", &["www.example.com."]),
                rs("*.apps.example.com", "A", &["10.0.0.9"]),
                rs("x.y.example.com", "TXT", &["\"hi\""]),
            ],
        )
        .unwrap();
        e.put_zone(
            &sb,
            "gcp/sub",
            "sub.example.com.",
            true,
            vec![rs("db.sub.example.com", "A", &["10.1.0.1"])],
        )
        .unwrap();

        let Lookup::Answer(a, _) = e.resolve(&sb, "WWW.example.com", "A") else {
            panic!()
        };
        assert_eq!(a[0].values.len(), 2);
        let Lookup::Answer(a, _) = e.resolve(&sb, "api.example.com.", "A") else {
            panic!()
        };
        assert_eq!((a[0].rtype.as_str(), a[1].rtype.as_str()), ("CNAME", "A"));
        let Lookup::Answer(a, _) = e.resolve(&sb, "foo.apps.example.com", "A") else {
            panic!()
        };
        assert_eq!(a[0].name, "foo.apps.example.com.");
        let Lookup::Answer(a, _) = e.resolve(&sb, "www.example.com", "AAAA") else {
            panic!()
        };
        assert!(a.is_empty());
        let Lookup::Answer(a, _) = e.resolve(&sb, "y.example.com", "A") else {
            panic!()
        };
        assert!(a.is_empty());
        assert!(matches!(
            e.resolve(&sb, "nope.example.com", "A"),
            Lookup::NxDomain(_)
        ));
        let Lookup::Answer(a, _) = e.resolve(&sb, "db.sub.example.com", "A") else {
            panic!()
        };
        assert_eq!(a[0].values, vec!["10.1.0.1"]);
        assert!(matches!(
            e.resolve(&sb, "www.example.com", "A"),
            Lookup::Answer(..)
        ));
        let Lookup::Answer(a, _) = e.resolve(&sb, "example.com", "SOA") else {
            panic!()
        };
        assert_eq!(a[0].rtype, "SOA");
        assert_eq!(e.resolve(&sb, "example.org", "A"), Lookup::Refused);
        e.delete_zone(&sb, "aws/Z1");
        assert_eq!(e.resolve(&sb, "www.example.com", "A"), Lookup::Refused);
    }
}
