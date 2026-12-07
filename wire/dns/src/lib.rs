#![forbid(unsafe_code)]
//! An authoritative DNS server over UDP and TCP on one port. It answers for every zone the
//! cloud DNS services hold in the dns engine, and for `localhost` names. It does not recurse:
//! names outside those zones get `REFUSED`.

pub mod codec;

use codec::{Message, Question, Rcode};
use mcle_engine_dns::{DnsEngine, Lookup, RecordSet};
use mcle_sdk::{Host, SandboxId, WireServer};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub struct DnsServer {
    engine: DnsEngine,
}

impl DnsServer {
    pub fn new(host: &Host) -> Self {
        DnsServer {
            engine: DnsEngine::new(host),
        }
    }

    fn lookup(&self, q: &Question) -> (Rcode, Vec<RecordSet>, Vec<RecordSet>) {
        let qtype = codec::type_name(q.qtype);
        match self.engine.resolve(&SandboxId::default(), &q.name, &qtype) {
            Lookup::Answer(a, soa) => {
                let auth = if a.is_empty() { vec![soa] } else { vec![] };
                (Rcode::NoError, a, auth)
            }
            Lookup::NxDomain(soa) => (Rcode::NxDomain, vec![], vec![soa]),
            Lookup::Refused => localhost(&q.name, &qtype),
        }
    }

    /// The response to one request, or `None` for a message that is not a query.
    pub fn answer(&self, req: &[u8], max: usize) -> Option<Vec<u8>> {
        let msg = match Message::parse(req) {
            Ok(m) => m,
            Err(id) => return id.map(|id| Message::error(id, Rcode::FormErr).encode(512)),
        };
        if msg.response {
            return None;
        }
        let mut out = msg.reply();
        match (msg.opcode, msg.questions.as_slice()) {
            (0, [q]) if q.qclass == 1 || q.qclass == 255 => {
                let (rcode, answers, authority) = self.lookup(q);
                out.rcode = rcode;
                out.authoritative = rcode != Rcode::Refused;
                out.answers = answers;
                out.authority = authority;
            }
            (0, _) => out.rcode = Rcode::FormErr,
            _ => out.rcode = Rcode::NotImp,
        }
        let limit = msg.udp_size.map_or(max, |s| max.max(usize::from(s)));
        Some(out.encode(limit))
    }
}

fn localhost(name: &str, qtype: &str) -> (Rcode, Vec<RecordSet>, Vec<RecordSet>) {
    let n = mcle_engine_dns::fqdn(name);
    if n != "localhost." && !n.ends_with(".localhost.") {
        return (Rcode::Refused, vec![], vec![]);
    }
    let rec = |t: &str, v: &str| RecordSet::new(&n, t, 0, vec![v.to_string()]);
    let answers = match qtype {
        "A" => vec![rec("A", "127.0.0.1")],
        "AAAA" => vec![rec("AAAA", "::1")],
        "ANY" => vec![rec("A", "127.0.0.1"), rec("AAAA", "::1")],
        _ => vec![],
    };
    (Rcode::NoError, answers, vec![])
}

#[async_trait::async_trait]
impl WireServer for DnsServer {
    fn name(&self) -> &'static str {
        "dns"
    }

    fn default_port(&self) -> u16 {
        5353
    }

    async fn serve(&self, listener: std::net::TcpListener) -> Result<(), String> {
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let tcp = tokio::net::TcpListener::from_std(listener).map_err(|e| e.to_string())?;
        let udp = Arc::new(
            tokio::net::UdpSocket::bind(addr)
                .await
                .map_err(|e| format!("udp {addr}: {e}"))?,
        );
        let me = Arc::new(DnsServer {
            engine: self.engine.clone(),
        });
        let m = me.clone();
        let u = udp.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            loop {
                let Ok((n, peer)) = u.recv_from(&mut buf).await else {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    continue;
                };
                if let Some(resp) = m.answer(&buf[..n], 512) {
                    let _ = u.send_to(&resp, peer).await;
                }
            }
        });
        loop {
            match tcp.accept().await {
                Ok((mut s, _)) => {
                    let m = me.clone();
                    tokio::spawn(async move {
                        loop {
                            let Ok(len) = s.read_u16().await else { return };
                            let mut req = vec![0u8; usize::from(len)];
                            if s.read_exact(&mut req).await.is_err() {
                                return;
                            }
                            let Some(resp) = m.answer(&req, 65_535) else {
                                return;
                            };
                            let Ok(n) = u16::try_from(resp.len()) else {
                                return;
                            };
                            if s.write_u16(n).await.is_err() || s.write_all(&resp).await.is_err() {
                                return;
                            }
                        }
                    });
                }
                Err(e) => {
                    tracing::warn!(error = %e, "dns accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn answers_queries() {
        let host = mcle_core::build_host(&mcle_core::CoreOptions::default()).unwrap();
        let s = DnsServer::new(&host);
        s.engine
            .put_zone(
                &SandboxId::default(),
                "k",
                "example.com",
                false,
                vec![
                    RecordSet::new("www.example.com", "A", 60, vec!["10.0.0.1".into()]),
                    RecordSet::new("example.com", "MX", 60, vec!["10 mail.example.com.".into()]),
                    RecordSet::new("example.com", "TXT", 60, vec!["\"v=spf1\" \"-all\"".into()]),
                ],
            )
            .unwrap();
        let ask = |name: &str, t: u16| {
            let q = codec::query(7, name, t);
            Message::parse(&s.answer(&q, 512).unwrap()).unwrap()
        };
        let r = ask("www.example.com", 1);
        assert_eq!((r.id, r.rcode, r.authoritative), (7, Rcode::NoError, true));
        assert_eq!(r.answers[0].values, vec!["10.0.0.1"]);
        let r = ask("example.com", 15);
        assert_eq!(r.answers[0].values, vec!["10 mail.example.com."]);
        let r = ask("example.com", 16);
        assert_eq!(r.answers[0].values, vec!["\"v=spf1\" \"-all\""]);
        let r = ask("nope.example.com", 1);
        assert_eq!(r.rcode, Rcode::NxDomain);
        assert_eq!(r.authority[0].rtype, "SOA");
        assert_eq!(ask("example.org", 1).rcode, Rcode::Refused);
        assert_eq!(ask("app.localhost", 28).answers[0].values, vec!["::1"]);
        assert!(s.answer(&[0, 1, 2], 512).is_none());
    }
}
