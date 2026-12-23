#![forbid(unsafe_code)]
//! Decodes gzip request bodies (RFC 1952 around RFC 1951 deflate), which the Cloudant SDKs and
//! the Azure Logs Ingestion client send.

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    bit: u32,
    nbits: u32,
}

impl Bits<'_> {
    fn need(&mut self, n: u32) -> Result<(), String> {
        while self.nbits < n {
            let b = *self.data.get(self.pos).ok_or("truncated deflate stream")?;
            self.pos += 1;
            self.bit |= (b as u32) << self.nbits;
            self.nbits += 8;
        }
        Ok(())
    }

    fn take(&mut self, n: u32) -> Result<u32, String> {
        if n == 0 {
            return Ok(0);
        }
        self.need(n)?;
        let v = self.bit & ((1u32 << n) - 1);
        self.bit >>= n;
        self.nbits -= n;
        Ok(v)
    }

    fn align(&mut self) {
        self.bit = 0;
        self.nbits = 0;
    }
}

/// Canonical Huffman decoding table: symbol counts per length and symbols in code order.
struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Huffman {
        let mut counts = [0u16; 16];
        for &l in lengths {
            counts[l as usize] += 1;
        }
        counts[0] = 0;
        let mut offs = [0u16; 16];
        for i in 1..16 {
            offs[i] = offs[i - 1] + counts[i - 1];
        }
        let mut symbols = vec![0u16; lengths.len()];
        for (s, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbols[offs[l as usize] as usize] = s as u16;
                offs[l as usize] += 1;
            }
        }
        Huffman { counts, symbols }
    }

    fn decode(&self, b: &mut Bits) -> Result<u16, String> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= b.take(1)? as i32;
            let count = self.counts[len] as i32;
            if code - count < first {
                return self
                    .symbols
                    .get((index + code - first) as usize)
                    .copied()
                    .ok_or_else(|| "bad huffman code".to_string());
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err("bad huffman code".into())
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

fn inflate_block(
    b: &mut Bits,
    out: &mut Vec<u8>,
    lit: &Huffman,
    dist: &Huffman,
    limit: usize,
) -> Result<(), String> {
    loop {
        let sym = lit.decode(b)?;
        match sym {
            0..=255 => out.push(sym as u8),
            256 => return Ok(()),
            _ => {
                let i = (sym - 257) as usize;
                let len = *LEN_BASE.get(i).ok_or("bad length code")? as usize
                    + b.take(LEN_EXTRA[i] as u32)? as usize;
                let d = dist.decode(b)? as usize;
                let dist = *DIST_BASE.get(d).ok_or("bad distance code")? as usize
                    + b.take(DIST_EXTRA[d] as u32)? as usize;
                if dist > out.len() {
                    return Err("distance too far back".into());
                }
                let start = out.len() - dist;
                for k in 0..len {
                    out.push(out[start + k]);
                }
            }
        }
        if out.len() > limit {
            return Err("decompressed body too large".into());
        }
    }
}

pub fn inflate(data: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    let mut b = Bits {
        data,
        pos: 0,
        bit: 0,
        nbits: 0,
    };
    let mut out = Vec::new();
    loop {
        let last = b.take(1)? == 1;
        match b.take(2)? {
            0 => {
                b.align();
                let p = b.pos;
                let hdr = data.get(p..p + 4).ok_or("truncated stored block")?;
                let len = u16::from_le_bytes([hdr[0], hdr[1]]) as usize;
                let body = data
                    .get(p + 4..p + 4 + len)
                    .ok_or("truncated stored block")?;
                out.extend_from_slice(body);
                if out.len() > limit {
                    return Err("decompressed body too large".into());
                }
                b.pos = p + 4 + len;
            }
            1 => {
                let mut l = [0u8; 288];
                l[..144].fill(8);
                l[144..256].fill(9);
                l[256..280].fill(7);
                l[280..].fill(8);
                inflate_block(
                    &mut b,
                    &mut out,
                    &Huffman::new(&l),
                    &Huffman::new(&[5u8; 30]),
                    limit,
                )?;
            }
            2 => {
                let hlit = b.take(5)? as usize + 257;
                let hdist = b.take(5)? as usize + 1;
                let hclen = b.take(4)? as usize + 4;
                const ORDER: [usize; 19] = [
                    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                ];
                let mut cl = [0u8; 19];
                for &o in ORDER.iter().take(hclen) {
                    cl[o] = b.take(3)? as u8;
                }
                let clh = Huffman::new(&cl);
                let mut lens = Vec::with_capacity(hlit + hdist);
                while lens.len() < hlit + hdist {
                    match clh.decode(&mut b)? {
                        s @ 0..=15 => lens.push(s as u8),
                        16 => {
                            let prev = *lens.last().ok_or("repeat with no previous length")?;
                            for _ in 0..3 + b.take(2)? {
                                lens.push(prev);
                            }
                        }
                        17 => lens.extend(std::iter::repeat_n(0, 3 + b.take(3)? as usize)),
                        _ => lens.extend(std::iter::repeat_n(0, 11 + b.take(7)? as usize)),
                    }
                }
                if lens.len() > hlit + hdist {
                    return Err("bad code lengths".into());
                }
                let (ll, dl) = lens.split_at(hlit);
                inflate_block(
                    &mut b,
                    &mut out,
                    &Huffman::new(ll),
                    &Huffman::new(dl),
                    limit,
                )?;
            }
            _ => return Err("bad block type".into()),
        }
        if last {
            return Ok(out);
        }
    }
}

/// The payload of a gzip member.
pub fn gunzip(data: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    if data.len() < 18 || data[0] != 0x1f || data[1] != 0x8b || data[2] != 8 {
        return Err("not a gzip stream".into());
    }
    let flags = data[3];
    let mut p = 10;
    if flags & 4 != 0 {
        let x = u16::from_le_bytes([data[p], *data.get(p + 1).ok_or("truncated gzip header")?])
            as usize;
        p += 2 + x;
    }
    for bit in [8u8, 16] {
        if flags & bit != 0 {
            while *data.get(p).ok_or("truncated gzip header")? != 0 {
                p += 1;
            }
            p += 1;
        }
    }
    if flags & 2 != 0 {
        p += 2;
    }
    inflate(data.get(p..).ok_or("truncated gzip header")?, limit)
}

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (n, slot) in table.iter_mut().enumerate() {
        *slot = (0..8).fold(n as u32, |c, _| (c >> 1) ^ (0xedb8_8320 * (c & 1)));
    }
    !data.iter().fold(!0u32, |c, b| {
        table[((c ^ u32::from(*b)) & 0xff) as usize] ^ (c >> 8)
    })
}

/// A gzip member holding `data` in stored blocks: valid for any reader, but no smaller.
pub fn gzip_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
    let mut chunks = data.chunks(0xffff).peekable();
    if chunks.peek().is_none() {
        out.extend([1, 0, 0, 0xff, 0xff]);
    }
    while let Some(c) = chunks.next() {
        let len = c.len() as u16;
        out.push(u8::from(chunks.peek().is_none()));
        out.extend(len.to_le_bytes());
        out.extend((!len).to_le_bytes());
        out.extend(c);
    }
    out.extend(crc32(data).to_le_bytes());
    out.extend((data.len() as u32).to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_and_fixed_blocks() {
        // `gzip -n` of "hello hello hello\n".
        let gz = [
            0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0xcb, 0x48, 0xcd, 0xc9,
            0xc9, 0x57, 0xc8, 0x40, 0x90, 0x5c, 0x00, 0x3b, 0x7c, 0x8a, 0xdf, 0x12, 0x00, 0x00,
            0x00,
        ];
        assert_eq!(gunzip(&gz, 1 << 20).unwrap(), b"hello hello hello\n");
        let stored = [0x01, 0x03, 0x00, 0xfc, 0xff, b'a', b'b', b'c'];
        assert_eq!(inflate(&stored, 10).unwrap(), b"abc");
        assert!(inflate(&stored, 2).is_err());
    }

    #[test]
    fn stored_members_read_back() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        for n in [0, 1, 0xffff, 0x10000, 200_000] {
            let data = vec![7u8; n];
            assert_eq!(gunzip(&gzip_stored(&data), n + 1), Ok(data));
        }
    }

    #[test]
    fn dynamic_blocks() {
        // Python: gzip.compress(40 JSON records, mtime=0), which uses dynamic Huffman codes.
        let hex = "1f8b08000000000002ffa5d5bb4e03311085e157895ca7f0dcc7b4b4f01618844408ec26db44bc3b5b4261593a294ff157df48732b8fe7d3d7f5d297f250b6532dc7f2d4b7feb1aff7cfd7f33e9fd7b77d2cfdfbdad7cba11ed6be6cfda5fc1c6fff539aa542c39667adf3b09559db64d8eaac25d6616cd3d86c18fb344e1fc65325a6c09d581387e268b89450c5a94409a792609c4aabe0542a8a53a91b4ea5cd712ae3c0a9cc12a7b26c389573c5a9dc08a7f2649c2a4870aa50c5a9220ca7caea38554ae054e98953656b3855937ac7ab72c2a95a639c8a059732bd03ca702722c79d480377a248dc89eb9ff3fa05dfbd5a4680090000";
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(0))
            .collect();
        let want: String = (0..40)
            .map(|i| {
                format!(
                    r#"{{"Computer":"vm{}","Level":"info","Msg":"request {} served"}},"#,
                    i % 7,
                    i * 31 % 1000
                )
            })
            .collect();
        assert_eq!(gunzip(&bytes, 1 << 20).as_deref(), Ok(want.as_bytes()));
        assert!(gunzip(&bytes, 100).is_err());
    }
}
