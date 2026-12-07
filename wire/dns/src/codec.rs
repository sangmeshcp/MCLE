//! DNS messages (RFC 1035) with EDNS(0) payload sizes, and record data for A, AAAA, NS, CNAME,
//! PTR, MX, TXT, SOA, SRV and CAA in presentation format.

use mcle_engine_dns::RecordSet;
use std::net::{Ipv4Addr, Ipv6Addr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rcode {
    NoError = 0,
    FormErr = 1,
    ServFail = 2,
    NxDomain = 3,
    NotImp = 4,
    Refused = 5,
}

impl Rcode {
    fn from(n: u16) -> Rcode {
        match n {
            0 => Rcode::NoError,
            1 => Rcode::FormErr,
            3 => Rcode::NxDomain,
            4 => Rcode::NotImp,
            5 => Rcode::Refused,
            _ => Rcode::ServFail,
        }
    }
}

const TYPES: &[(u16, &str)] = &[
    (1, "A"),
    (2, "NS"),
    (5, "CNAME"),
    (6, "SOA"),
    (12, "PTR"),
    (15, "MX"),
    (16, "TXT"),
    (28, "AAAA"),
    (33, "SRV"),
    (41, "OPT"),
    (255, "ANY"),
    (257, "CAA"),
];

pub fn type_name(t: u16) -> String {
    TYPES
        .iter()
        .find(|(n, _)| *n == t)
        .map_or_else(|| format!("TYPE{t}"), |(_, s)| (*s).to_string())
}

fn type_code(s: &str) -> Option<u16> {
    TYPES.iter().find(|(_, n)| *n == s).map(|(c, _)| *c)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub name: String,
    pub qtype: u16,
    pub qclass: u16,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub id: u16,
    pub response: bool,
    pub opcode: u8,
    pub authoritative: bool,
    pub truncated: bool,
    pub recursion_desired: bool,
    pub rcode: Rcode,
    pub questions: Vec<Question>,
    pub answers: Vec<RecordSet>,
    pub authority: Vec<RecordSet>,
    /// The EDNS(0) payload size the sender advertised.
    pub udp_size: Option<u16>,
}

struct Reader<'a> {
    d: &'a [u8],
    p: usize,
}

impl Reader<'_> {
    fn u8(&mut self) -> Option<u8> {
        let b = *self.d.get(self.p)?;
        self.p += 1;
        Some(b)
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from(self.u8()?) << 8 | u16::from(self.u8()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from(self.u16()?) << 16 | u32::from(self.u16()?))
    }
    fn bytes(&mut self, n: usize) -> Option<&[u8]> {
        let s = self.d.get(self.p..self.p + n)?;
        self.p += n;
        Some(s)
    }
    fn name(&mut self) -> Option<String> {
        let mut labels: Vec<String> = vec![];
        let mut p = self.p;
        let mut jumped = false;
        for _ in 0..128 {
            let len = *self.d.get(p)?;
            if len & 0xc0 == 0xc0 {
                let target = usize::from(len & 0x3f) << 8 | usize::from(*self.d.get(p + 1)?);
                if !jumped {
                    self.p = p + 2;
                }
                jumped = true;
                p = target;
                continue;
            }
            p += 1;
            if len == 0 {
                if !jumped {
                    self.p = p;
                }
                let n = labels.join(".");
                return Some(format!("{n}."));
            }
            let l = self.d.get(p..p + usize::from(len))?;
            labels.push(String::from_utf8_lossy(l).to_ascii_lowercase());
            p += usize::from(len);
        }
        None
    }
}

fn put_name(out: &mut Vec<u8>, name: &str) -> bool {
    for l in name
        .trim_end_matches('.')
        .split('.')
        .filter(|l| !l.is_empty())
    {
        let Ok(n) = u8::try_from(l.len()) else {
            return false;
        };
        if n > 63 {
            return false;
        }
        out.push(n);
        out.extend_from_slice(l.as_bytes());
    }
    out.push(0);
    true
}

/// Splits TXT presentation data into its character strings: quoted strings, or the whole
/// value when it is not quoted.
fn txt_strings(v: &str) -> Vec<Vec<u8>> {
    let t = v.trim();
    if !t.starts_with('"') {
        return vec![t.as_bytes().to_vec()];
    }
    let mut out = vec![];
    let mut cur: Option<Vec<u8>> = None;
    let mut chars = t.bytes();
    while let Some(c) = chars.next() {
        match (c, cur.as_mut()) {
            (b'"', None) => cur = Some(vec![]),
            (b'"', Some(_)) => out.extend(cur.take()),
            (b'\\', Some(s)) => s.extend(chars.next()),
            (c, Some(s)) => s.push(c),
            _ => {}
        }
    }
    out.extend(cur);
    out
}

fn rdata(rtype: &str, v: &str) -> Option<Vec<u8>> {
    let f: Vec<&str> = v.split_whitespace().collect();
    let mut out = vec![];
    let num = |s: &str| s.parse::<u32>().ok();
    match rtype {
        "A" => out.extend(v.trim().parse::<Ipv4Addr>().ok()?.octets()),
        "AAAA" => out.extend(v.trim().parse::<Ipv6Addr>().ok()?.octets()),
        "NS" | "CNAME" | "PTR" => {
            put_name(&mut out, f.first()?).then_some(())?;
        }
        "MX" => {
            out.extend(u16::try_from(num(f.first()?)?).ok()?.to_be_bytes());
            put_name(&mut out, f.get(1)?).then_some(())?;
        }
        "SRV" => {
            for x in &f[..3.min(f.len())] {
                out.extend(u16::try_from(num(x)?).ok()?.to_be_bytes());
            }
            put_name(&mut out, f.get(3)?).then_some(())?;
        }
        "SOA" => {
            put_name(&mut out, f.first()?).then_some(())?;
            put_name(&mut out, f.get(1)?).then_some(())?;
            for x in f.get(2..7)? {
                out.extend(num(x)?.to_be_bytes());
            }
        }
        "TXT" => {
            for s in txt_strings(v) {
                for chunk in s.chunks(255).chain((s.is_empty()).then_some(&[][..])) {
                    out.push(u8::try_from(chunk.len()).ok()?);
                    out.extend_from_slice(chunk);
                }
            }
        }
        "CAA" => {
            let flags = u8::try_from(num(f.first()?)?).ok()?;
            let tag = f.get(1)?;
            let value = v
                .splitn(3, char::is_whitespace)
                .nth(2)?
                .trim()
                .trim_matches('"');
            out.push(flags);
            out.push(u8::try_from(tag.len()).ok()?);
            out.extend_from_slice(tag.as_bytes());
            out.extend_from_slice(value.as_bytes());
        }
        _ => return None,
    }
    Some(out)
}

fn present(rtype: &str, r: &mut Reader, len: usize) -> Option<String> {
    let end = r.p + len;
    let s = match rtype {
        "A" => Ipv4Addr::from(<[u8; 4]>::try_from(r.bytes(4)?).ok()?).to_string(),
        "AAAA" => Ipv6Addr::from(<[u8; 16]>::try_from(r.bytes(16)?).ok()?).to_string(),
        "NS" | "CNAME" | "PTR" => r.name()?,
        "MX" => format!("{} {}", r.u16()?, r.name()?),
        "SRV" => format!("{} {} {} {}", r.u16()?, r.u16()?, r.u16()?, r.name()?),
        "SOA" => {
            let (m, n) = (r.name()?, r.name()?);
            let nums: Option<Vec<String>> =
                (0..5).map(|_| r.u32().map(|x| x.to_string())).collect();
            format!("{m} {n} {}", nums?.join(" "))
        }
        "TXT" => {
            let mut parts = vec![];
            while r.p < end {
                let n = usize::from(r.u8()?);
                parts.push(format!("\"{}\"", String::from_utf8_lossy(r.bytes(n)?)));
            }
            parts.join(" ")
        }
        "CAA" => {
            let flags = r.u8()?;
            let n = usize::from(r.u8()?);
            let tag = String::from_utf8_lossy(r.bytes(n)?).to_string();
            let value = String::from_utf8_lossy(r.bytes(end.checked_sub(r.p)?)?).to_string();
            format!("{flags} {tag} \"{value}\"")
        }
        _ => {
            r.bytes(len)?;
            String::new()
        }
    };
    r.p = end;
    Some(s)
}

impl Message {
    /// Parses a message; on failure returns the ID when the header was readable.
    pub fn parse(d: &[u8]) -> Result<Message, Option<u16>> {
        let mut r = Reader { d, p: 0 };
        let (Some(id), Some(flags)) = (r.u16(), r.u16()) else {
            return Err(None);
        };
        let bad = || Some(id);
        let counts: Vec<u16> = (0..4)
            .map(|_| r.u16())
            .collect::<Option<_>>()
            .ok_or_else(bad)?;
        let mut m = Message {
            id,
            response: flags & 0x8000 != 0,
            opcode: ((flags >> 11) & 0xf) as u8,
            authoritative: flags & 0x0400 != 0,
            truncated: flags & 0x0200 != 0,
            recursion_desired: flags & 0x0100 != 0,
            rcode: Rcode::from(flags & 0xf),
            questions: vec![],
            answers: vec![],
            authority: vec![],
            udp_size: None,
        };
        for _ in 0..counts[0] {
            let name = r.name().ok_or_else(bad)?;
            let (qtype, qclass) = (r.u16().ok_or_else(bad)?, r.u16().ok_or_else(bad)?);
            m.questions.push(Question {
                name,
                qtype,
                qclass,
            });
        }
        for (section, &count) in counts.iter().enumerate().skip(1) {
            for _ in 0..count {
                let name = r.name().ok_or_else(bad)?;
                let t = r.u16().ok_or_else(bad)?;
                let class = r.u16().ok_or_else(bad)?;
                let ttl = r.u32().ok_or_else(bad)?;
                let len = usize::from(r.u16().ok_or_else(bad)?);
                if t == 41 {
                    m.udp_size = Some(class);
                    r.bytes(len).ok_or_else(bad)?;
                    continue;
                }
                let tn = type_name(t);
                let v = present(&tn, &mut r, len).ok_or_else(bad)?;
                let list = match section {
                    1 => &mut m.answers,
                    2 => &mut m.authority,
                    _ => continue,
                };
                match list.iter_mut().find(|x| x.name == name && x.rtype == tn) {
                    Some(x) => x.values.push(v),
                    None => list.push(RecordSet {
                        name,
                        rtype: tn,
                        ttl,
                        values: vec![v],
                    }),
                }
            }
        }
        Ok(m)
    }

    pub fn error(id: u16, rcode: Rcode) -> Message {
        Message {
            id,
            response: true,
            opcode: 0,
            authoritative: false,
            truncated: false,
            recursion_desired: false,
            rcode,
            questions: vec![],
            answers: vec![],
            authority: vec![],
            udp_size: None,
        }
    }

    pub fn reply(&self) -> Message {
        Message {
            response: true,
            recursion_desired: self.recursion_desired,
            opcode: self.opcode,
            questions: self.questions.clone(),
            udp_size: self.udp_size.map(|_| 4096),
            ..Message::error(self.id, Rcode::NoError)
        }
    }

    fn header(&self, counts: [usize; 4], truncated: bool) -> Vec<u8> {
        let mut flags: u16 = u16::from(self.opcode & 0xf) << 11 | self.rcode as u16;
        for (on, bit) in [
            (self.response, 0x8000),
            (self.authoritative, 0x0400),
            (truncated, 0x0200),
            (self.recursion_desired, 0x0100),
        ] {
            if on {
                flags |= bit;
            }
        }
        let mut out = vec![];
        out.extend(self.id.to_be_bytes());
        out.extend(flags.to_be_bytes());
        for c in counts {
            out.extend(u16::try_from(c).unwrap_or(u16::MAX).to_be_bytes());
        }
        out
    }

    /// Encodes the message; when it exceeds `limit` bytes, records are dropped and TC is set.
    pub fn encode(&self, limit: usize) -> Vec<u8> {
        let mut qs = vec![];
        for q in &self.questions {
            put_name(&mut qs, &q.name);
            qs.extend(q.qtype.to_be_bytes());
            qs.extend(q.qclass.to_be_bytes());
        }
        let rrs = |sets: &[RecordSet]| -> Vec<Vec<u8>> {
            let mut out = vec![];
            for s in sets {
                let Some(t) = type_code(&s.rtype) else {
                    continue;
                };
                for v in &s.values {
                    let Some(data) = rdata(&s.rtype, v) else {
                        continue;
                    };
                    let Ok(len) = u16::try_from(data.len()) else {
                        continue;
                    };
                    let mut rr = vec![];
                    if !put_name(&mut rr, &s.name) {
                        continue;
                    }
                    rr.extend(t.to_be_bytes());
                    rr.extend(1u16.to_be_bytes());
                    rr.extend(s.ttl.to_be_bytes());
                    rr.extend(len.to_be_bytes());
                    rr.extend(data);
                    out.push(rr);
                }
            }
            out
        };
        let (an, ns) = (rrs(&self.answers), rrs(&self.authority));
        let opt: Vec<u8> = match self.udp_size {
            Some(size) => {
                let mut o = vec![0];
                o.extend(41u16.to_be_bytes());
                o.extend(size.to_be_bytes());
                o.extend([0u8; 6]);
                o
            }
            None => vec![],
        };
        let mut body = qs;
        let mut counts = [self.questions.len(), 0, 0, usize::from(!opt.is_empty())];
        let mut truncated = false;
        for (i, section) in [(1, an), (2, ns)] {
            for rr in section {
                if truncated || 12 + body.len() + rr.len() + opt.len() > limit {
                    truncated = true;
                    break;
                }
                body.extend(rr);
                counts[i] += 1;
            }
        }
        body.extend(opt);
        let mut out = self.header(counts, truncated);
        out.extend(body);
        out
    }
}

/// A recursive-desired query for `name`.
pub fn query(id: u16, name: &str, qtype: u16) -> Vec<u8> {
    Message {
        recursion_desired: true,
        questions: vec![Question {
            name: mcle_engine_dns::fqdn(name),
            qtype,
            qclass: 1,
        }],
        response: false,
        ..Message::error(id, Rcode::NoError)
    }
    .encode(512)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_record_data() {
        for (t, v) in [
            ("A", "192.0.2.1"),
            ("AAAA", "2001:db8::1"),
            ("CNAME", "x.example.com."),
            ("MX", "10 mail.example.com."),
            ("SRV", "1 2 443 svc.example.com."),
            (
                "SOA",
                "ns1.example.com. admin.example.com. 1 7200 900 1209600 300",
            ),
            ("TXT", "\"a b\" \"c\""),
            ("CAA", "0 issue \"letsencrypt.org\""),
        ] {
            let mut m = Message::error(1, Rcode::NoError);
            m.answers
                .push(RecordSet::new("n.example.com", t, 30, vec![v.into()]));
            let back = Message::parse(&m.encode(512)).unwrap();
            assert_eq!(back.answers[0].values, vec![v.to_string()], "{t}");
        }
        assert_eq!(txt_strings("plain text"), vec![b"plain text".to_vec()]);
        assert_eq!(txt_strings(r#""a\"b""#), vec![b"a\"b".to_vec()]);
    }

    #[test]
    fn truncates_and_follows_pointers() {
        let mut m = Message::error(1, Rcode::NoError);
        let values: Vec<String> = (0..60).map(|i| format!("10.0.0.{i}")).collect();
        m.answers
            .push(RecordSet::new("many.example.com", "A", 30, values));
        let wire = m.encode(512);
        assert!(wire.len() <= 512);
        let back = Message::parse(&wire).unwrap();
        assert!(back.truncated && back.answers[0].values.len() < 60);
        // www.example.com. A? with the answer name compressed to the question.
        let mut d = query(9, "www.example.com", 1);
        d[2] |= 0x80;
        d[7] = 1;
        d.extend([0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 1, 2, 3, 4]);
        let back = Message::parse(&d).unwrap();
        assert_eq!(back.answers[0].name, "www.example.com.");
        assert_eq!(back.answers[0].values, vec!["1.2.3.4"]);
    }
}
