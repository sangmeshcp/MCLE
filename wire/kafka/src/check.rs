//! Walks a request before kafka-protocol decodes it. The decoder reserves room for every
//! claimed count before reading the elements, so each length must be backed by bytes and the
//! number of elements bounded.

use kafka_protocol::messages::ApiKey;

/// Array elements and tagged fields in one request.
const MAX_ELEMENTS: usize = 100_000;
/// Records, and record headers, in the batches of one partition.
const MAX_RECORDS: usize = 1_000_000;

#[derive(Debug)]
pub struct Refused;

#[derive(Debug, PartialEq)]
pub enum BadBatch {
    Corrupt,
    Compressed,
}

enum Kind {
    Fixed(usize),
    /// String with an int16 length, or a compact one in flexible versions.
    Str,
    /// Bytes or records with an int32 length, or compact.
    Bytes,
    /// Array of primitives.
    List(&'static Kind),
    /// Array of structs, each ending in tagged fields in flexible versions.
    Array(&'static [Field]),
}

/// A field present in versions `from..=to`.
struct Field {
    from: i16,
    to: i16,
    kind: Kind,
}

// Macros, not functions: the nested tables are only 'static as plain literals.
macro_rules! between {
    ($from:expr, $to:expr, $kind:expr $(,)?) => {
        Field {
            from: $from,
            to: $to,
            kind: $kind,
        }
    };
}
macro_rules! all {
    ($kind:expr $(,)?) => {
        between!(0, i16::MAX, $kind)
    };
}
macro_rules! since {
    ($from:expr, $kind:expr $(,)?) => {
        between!($from, i16::MAX, $kind)
    };
}
macro_rules! until {
    ($to:expr, $kind:expr $(,)?) => {
        between!(0, $to, $kind)
    };
}

use Kind::{Array, Bytes, Fixed, List, Str};

const I8: Kind = Fixed(1);
const I16: Kind = Fixed(2);
const I32: Kind = Fixed(4);
const I64: Kind = Fixed(8);
const UUID: Kind = Fixed(16);

/// Request bodies, in wire order, for the versions `supported` accepts.
fn layout(k: ApiKey) -> Option<&'static [Field]> {
    Some(match k {
        ApiKey::Produce => &[
            all!(Str),
            all!(I16),
            all!(I32),
            all!(Array(&[all!(Str), all!(Array(&[all!(I32), all!(Bytes)]))])),
        ],
        ApiKey::Fetch => &[
            all!(I32),
            all!(I32),
            all!(I32),
            all!(I32),
            all!(I8),
            since!(7, I32),
            since!(7, I32),
            all!(Array(&[
                all!(Str),
                all!(Array(&[
                    all!(I32),
                    since!(9, I32),
                    all!(I64),
                    since!(12, I32),
                    since!(5, I64),
                    all!(I32),
                ])),
            ])),
            since!(7, Array(&[all!(Str), all!(List(&I32))])),
            since!(11, Str),
        ],
        ApiKey::ListOffsets => &[
            all!(I32),
            since!(2, I8),
            all!(Array(&[
                all!(Str),
                all!(Array(&[all!(I32), since!(4, I32), all!(I64)])),
            ])),
        ],
        ApiKey::Metadata => &[
            all!(Array(&[since!(10, UUID), all!(Str)])),
            since!(4, I8),
            between!(8, 10, I8),
            since!(8, I8),
        ],
        ApiKey::OffsetCommit => &[
            all!(Str),
            all!(I32),
            all!(Str),
            since!(7, Str),
            until!(4, I64),
            all!(Array(&[
                all!(Str),
                all!(Array(&[all!(I32), all!(I64), since!(6, I32), all!(Str)])),
            ])),
        ],
        ApiKey::OffsetFetch => &[
            until!(7, Str),
            until!(7, Array(&[all!(Str), all!(List(&I32))])),
            since!(
                8,
                Array(&[all!(Str), all!(Array(&[all!(Str), all!(List(&I32))]))]),
            ),
            since!(7, I8),
        ],
        ApiKey::FindCoordinator => &[until!(3, Str), since!(1, I8), since!(4, List(&Str))],
        ApiKey::JoinGroup => &[
            all!(Str),
            all!(I32),
            since!(1, I32),
            all!(Str),
            since!(5, Str),
            all!(Str),
            all!(Array(&[all!(Str), all!(Bytes)])),
        ],
        ApiKey::Heartbeat => &[all!(Str), all!(I32), all!(Str), since!(3, Str)],
        ApiKey::LeaveGroup => &[
            all!(Str),
            until!(2, Str),
            since!(3, Array(&[all!(Str), all!(Str)])),
        ],
        ApiKey::SyncGroup => &[
            all!(Str),
            all!(I32),
            all!(Str),
            since!(3, Str),
            since!(5, Str),
            since!(5, Str),
            all!(Array(&[all!(Str), all!(Bytes)])),
        ],
        ApiKey::ListGroups => &[since!(4, List(&Str))],
        ApiKey::SaslHandshake => &[all!(Str)],
        ApiKey::ApiVersions => &[since!(3, Str), since!(3, Str)],
        ApiKey::CreateTopics => &[
            all!(Array(&[
                all!(Str),
                all!(I32),
                all!(I16),
                all!(Array(&[all!(I32), all!(List(&I32))])),
                all!(Array(&[all!(Str), all!(Str)])),
            ])),
            all!(I32),
            all!(I8),
        ],
        ApiKey::DeleteTopics => &[
            since!(6, Array(&[all!(Str), all!(UUID)])),
            until!(5, List(&Str)),
            all!(I32),
        ],
        ApiKey::InitProducerId => &[all!(Str), all!(I32), since!(3, I64), since!(3, I16)],
        ApiKey::SaslAuthenticate => &[all!(Bytes)],
        ApiKey::DescribeConfigs => &[
            all!(Array(&[all!(I8), all!(Str), all!(List(&Str))])),
            since!(1, I8),
            since!(3, I8),
        ],
        ApiKey::AlterConfigs => &[
            all!(Array(&[
                all!(I8),
                all!(Str),
                all!(Array(&[all!(Str), all!(Str)])),
            ])),
            all!(I8),
        ],
        ApiKey::IncrementalAlterConfigs => &[
            all!(Array(&[
                all!(I8),
                all!(Str),
                all!(Array(&[all!(Str), all!(I8), all!(Str)])),
            ])),
            all!(I8),
        ],
        ApiKey::CreatePartitions => &[
            all!(Array(&[
                all!(Str),
                all!(I32),
                all!(Array(&[all!(List(&I32))])),
            ])),
            all!(I32),
            all!(I8),
        ],
        _ => return None,
    })
}

struct Walker<'a> {
    buf: &'a [u8],
    at: usize,
    version: i16,
    flexible: bool,
    elements: usize,
    /// Where each length or count starts, and how wide it is (0 for a varint).
    #[cfg(test)]
    lengths: Vec<(usize, usize)>,
}

impl<'a> Walker<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Walker {
            buf,
            at: 0,
            version: 0,
            flexible: false,
            elements: 0,
            #[cfg(test)]
            lengths: Vec::new(),
        }
    }

    fn left(&self) -> usize {
        self.buf.len() - self.at
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Refused> {
        if n > self.left() {
            return Err(Refused);
        }
        let out = &self.buf[self.at..self.at + n];
        self.at += n;
        Ok(out)
    }

    fn int(&mut self, width: usize) -> Result<i64, Refused> {
        let bytes = self.take(width)?;
        let sign = if bytes[0] & 0x80 != 0 { -1 } else { 0 };
        Ok(bytes.iter().fold(sign, |v, b| (v << 8) | i64::from(*b)))
    }

    /// The decoder's own reading of a varint: at most `max` bytes, whatever the last one says.
    fn varint(&mut self, max: usize) -> Result<u64, Refused> {
        let mut value = 0u64;
        for i in 0..max {
            let b = self.take(1)?[0];
            value |= u64::from(b & 0x7f) << (i * 7);
            if b < 0x80 {
                break;
            }
        }
        Ok(value)
    }

    fn uvarint(&mut self) -> Result<u32, Refused> {
        Ok(self.varint(5)? as u32)
    }

    fn zigzag(&mut self) -> Result<i32, Refused> {
        let v = self.uvarint()?;
        Ok(((v >> 1) as i32) ^ -((v & 1) as i32))
    }

    fn mark(&mut self, _width: usize) {
        #[cfg(test)]
        self.lengths.push((self.at, _width));
    }

    /// A length or count; None for null.
    fn length(&mut self, width: usize) -> Result<Option<usize>, Refused> {
        let n = if self.flexible {
            self.mark(0);
            i64::from(self.uvarint()?) - 1
        } else {
            self.mark(width);
            self.int(width)?
        };
        match n {
            -1 => Ok(None),
            n => usize::try_from(n)
                .ok()
                .filter(|n| *n <= self.left())
                .map(Some)
                .ok_or(Refused),
        }
    }

    fn element(&mut self, n: usize) -> Result<(), Refused> {
        self.elements = self.elements.saturating_add(n);
        (self.elements <= MAX_ELEMENTS).then_some(()).ok_or(Refused)
    }

    fn value(&mut self, kind: &Kind) -> Result<(), Refused> {
        match kind {
            Fixed(n) => {
                self.take(*n)?;
            }
            Str => {
                if let Some(n) = self.length(2)? {
                    self.take(n)?;
                }
            }
            Bytes => {
                if let Some(n) = self.length(4)? {
                    self.take(n)?;
                }
            }
            List(of) => {
                let n = self.length(4)?.unwrap_or(0);
                self.element(n)?;
                for _ in 0..n {
                    self.value(of)?;
                }
            }
            Array(fields) => {
                let n = self.length(4)?.unwrap_or(0);
                self.element(n)?;
                for _ in 0..n {
                    self.fields(fields)?;
                    self.tags(None)?;
                }
            }
        }
        Ok(())
    }

    fn fields(&mut self, fields: &[Field]) -> Result<(), Refused> {
        let version = self.version;
        for f in fields {
            if (f.from..=f.to).contains(&version) {
                self.value(&f.kind)?;
            }
        }
        Ok(())
    }

    /// `api` is set for the tagged fields closing a request body.
    fn tags(&mut self, api: Option<ApiKey>) -> Result<(), Refused> {
        if !self.flexible {
            return Ok(());
        }
        self.mark(0);
        let n = self.uvarint()? as usize;
        if n > self.left() {
            return Err(Refused);
        }
        self.element(n)?;
        for _ in 0..n {
            let tag = self.uvarint()?;
            self.mark(0);
            let size = self.uvarint()? as usize;
            match (api, tag) {
                // Fetch's cluster id is decoded as a string, whatever size the tag claims.
                (Some(ApiKey::Fetch), 0) => self.value(&Str)?,
                // ReplicaState does not exist in the accepted versions.
                (Some(ApiKey::Fetch), 1) => return Err(Refused),
                _ => {
                    self.take(size)?;
                }
            }
        }
        Ok(())
    }

    fn request(&mut self, k: ApiKey, version: i16) -> Result<(), Refused> {
        self.version = version;
        // Header: key, version, correlation id, then a client id that is never compact.
        self.take(8)?;
        self.value(&Str)?;
        self.flexible = k.request_header_version(version) >= 2;
        self.tags(None)?;
        self.fields(layout(k).ok_or(Refused)?)?;
        self.tags(Some(k))
    }
}

/// Checks a whole request frame, header included.
pub fn request(k: ApiKey, version: i16, frame: &[u8]) -> Result<(), Refused> {
    Walker::new(frame).request(k, version)
}

/// Checks the record batches of one partition: every record and header a batch claims must be
/// there. Compressed batches are not served.
pub fn batches(buf: &[u8]) -> Result<(), BadBatch> {
    let (mut records, mut headers) = (0usize, 0usize);
    let mut w = Walker::new(buf);
    while w.left() > 0 {
        let corrupt = |_: Refused| BadBatch::Corrupt;
        w.take(8).map_err(corrupt)?;
        let len = usize::try_from(w.int(4).map_err(corrupt)?).map_err(|_| BadBatch::Corrupt)?;
        let mut b = Walker::new(w.take(len).map_err(corrupt)?);
        b.take(4).map_err(corrupt)?;
        if b.int(1).map_err(corrupt)? != 2 {
            return Err(BadBatch::Corrupt);
        }
        b.take(4).map_err(corrupt)?;
        if b.int(2).map_err(corrupt)? & 0x7 != 0 {
            return Err(BadBatch::Compressed);
        }
        b.take(34).map_err(corrupt)?;
        let count = usize::try_from(b.int(4).map_err(corrupt)?).map_err(|_| BadBatch::Corrupt)?;
        records = records.saturating_add(count);
        if records > MAX_RECORDS {
            return Err(BadBatch::Corrupt);
        }
        for _ in 0..count {
            record(&mut b, &mut headers).map_err(corrupt)?;
        }
    }
    Ok(())
}

fn record(b: &mut Walker<'_>, headers: &mut usize) -> Result<(), Refused> {
    let size = usize::try_from(b.zigzag()?).map_err(|_| Refused)?;
    let mut r = Walker::new(b.take(size)?);
    let skip = |r: &mut Walker<'_>, nullable: bool| match r.zigzag()? {
        -1 if nullable => Ok(()),
        n => r.take(usize::try_from(n).map_err(|_| Refused)?).map(|_| ()),
    };
    r.take(1)?;
    r.varint(10)?;
    r.uvarint()?;
    skip(&mut r, true)?;
    skip(&mut r, true)?;
    let n = usize::try_from(r.zigzag()?).map_err(|_| Refused)?;
    *headers = headers.saturating_add(n);
    if *headers > MAX_RECORDS {
        return Err(Refused);
    }
    for _ in 0..n {
        skip(&mut r, false)?;
        skip(&mut r, true)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
