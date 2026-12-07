//! Decoding of `Content-Encoding: gzip` request bodies (RFC 1952 around RFC 1951 DEFLATE),
//! which the Logs Ingestion client always sends.

const MAX_OUT: usize = 64 << 20;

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
const CL_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
    buf: u32,
    n: u32,
}

impl Bits<'_> {
    fn take(&mut self, k: u32) -> Result<u32, String> {
        while self.n < k {
            let b = *self.d.get(self.pos).ok_or("truncated deflate stream")?;
            self.pos += 1;
            self.buf |= u32::from(b) << self.n;
            self.n += 8;
        }
        let v = self.buf & ((1u32 << k) - 1);
        self.buf = self.buf.checked_shr(k).unwrap_or(0);
        self.n -= k;
        Ok(v)
    }
}

struct Huffman {
    count: [u16; 16],
    sym: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Self {
        let mut count = [0u16; 16];
        for &l in lengths {
            count[l as usize] += 1;
        }
        count[0] = 0;
        let mut offs = [0u16; 16];
        for i in 1..15 {
            offs[i + 1] = offs[i] + count[i];
        }
        let mut sym = vec![0u16; lengths.len()];
        for (s, &l) in lengths.iter().enumerate() {
            if l != 0 {
                sym[offs[l as usize] as usize] = s as u16;
                offs[l as usize] += 1;
            }
        }
        Huffman { count, sym }
    }

    fn decode(&self, b: &mut Bits) -> Result<u16, String> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= b.take(1)? as i32;
            let count = i32::from(self.count[len]);
            if code - count < first {
                return self
                    .sym
                    .get((index + code - first) as usize)
                    .copied()
                    .ok_or_else(|| "bad huffman code".to_string());
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("bad huffman code".into())
    }
}

fn codes(b: &mut Bits, lit: &Huffman, dist: &Huffman, out: &mut Vec<u8>) -> Result<(), String> {
    loop {
        let s = lit.decode(b)? as usize;
        if s < 256 {
            out.push(s as u8);
        } else if s == 256 {
            return Ok(());
        } else {
            let i = s - 257;
            if i >= 29 {
                return Err("bad length code".into());
            }
            let len = LEN_BASE[i] as usize + b.take(u32::from(LEN_EXTRA[i]))? as usize;
            let d = dist.decode(b)? as usize;
            if d >= 30 {
                return Err("bad distance code".into());
            }
            let back = DIST_BASE[d] as usize + b.take(u32::from(DIST_EXTRA[d]))? as usize;
            if back > out.len() {
                return Err("distance too far back".into());
            }
            let start = out.len() - back;
            for k in 0..len {
                out.push(out[start + k]);
            }
        }
        if out.len() > MAX_OUT {
            return Err("decompressed body too large".into());
        }
    }
}

fn dynamic(b: &mut Bits) -> Result<(Huffman, Huffman), String> {
    let nlen = b.take(5)? as usize + 257;
    let ndist = b.take(5)? as usize + 1;
    let ncode = b.take(4)? as usize + 4;
    let mut cl = [0u8; 19];
    for &i in CL_ORDER.iter().take(ncode) {
        cl[i] = b.take(3)? as u8;
    }
    let clh = Huffman::new(&cl);
    let mut lengths = Vec::with_capacity(nlen + ndist);
    while lengths.len() < nlen + ndist {
        let sym = clh.decode(b)?;
        let (val, rep) = match sym {
            0..=15 => (sym as u8, 1),
            16 => (
                *lengths.last().ok_or("repeat with no previous length")?,
                3 + b.take(2)?,
            ),
            17 => (0, 3 + b.take(3)?),
            _ => (0, 11 + b.take(7)?),
        };
        for _ in 0..rep {
            lengths.push(val);
        }
    }
    if lengths.len() > nlen + ndist {
        return Err("too many code lengths".into());
    }
    Ok((
        Huffman::new(&lengths[..nlen]),
        Huffman::new(&lengths[nlen..]),
    ))
}

pub fn inflate(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut b = Bits {
        d: data,
        pos: 0,
        buf: 0,
        n: 0,
    };
    let mut out = Vec::new();
    loop {
        let last = b.take(1)? == 1;
        match b.take(2)? {
            0 => {
                b.buf = 0;
                b.n = 0;
                let h = data.get(b.pos..b.pos + 4).ok_or("truncated stored block")?;
                let len = u16::from_le_bytes([h[0], h[1]]) as usize;
                if len != !u16::from_le_bytes([h[2], h[3]]) as usize {
                    return Err("stored block length mismatch".into());
                }
                b.pos += 4;
                let chunk = data
                    .get(b.pos..b.pos + len)
                    .ok_or("truncated stored block")?;
                out.extend_from_slice(chunk);
                b.pos += len;
            }
            1 => {
                let mut l = [8u8; 288];
                l[144..256].fill(9);
                l[256..280].fill(7);
                codes(&mut b, &Huffman::new(&l), &Huffman::new(&[5; 30]), &mut out)?;
            }
            2 => {
                let (lit, dist) = dynamic(&mut b)?;
                codes(&mut b, &lit, &dist, &mut out)?;
            }
            _ => return Err("bad block type".into()),
        }
        if out.len() > MAX_OUT {
            return Err("decompressed body too large".into());
        }
        if last {
            return Ok(out);
        }
    }
}

pub fn gunzip(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 18 || data[0] != 0x1f || data[1] != 0x8b || data[2] != 8 {
        return Err("not a gzip stream".into());
    }
    let flags = data[3];
    let mut p = 10;
    if flags & 4 != 0 {
        let x = data.get(p..p + 2).ok_or("truncated gzip header")?;
        p += 2 + u16::from_le_bytes([x[0], x[1]]) as usize;
    }
    for bit in [8, 16] {
        if flags & bit != 0 {
            let end = data
                .get(p..)
                .and_then(|r| r.iter().position(|&c| c == 0))
                .ok_or("truncated gzip header")?;
            p += end + 1;
        }
    }
    if flags & 2 != 0 {
        p += 2;
    }
    inflate(data.get(p..).ok_or("truncated gzip header")?)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn stored_fixed_and_dynamic_blocks() {
        // Python: gzip.compress(b"hello hello hello", mtime=0) (fixed Huffman codes).
        let fixed = [
            31, 139, 8, 0, 0, 0, 0, 0, 2, 255, 203, 72, 205, 201, 201, 87, 200, 64, 144, 0, 128,
            136, 249, 229, 17, 0, 0, 0,
        ];
        assert_eq!(gunzip(&fixed).unwrap(), b"hello hello hello");
        // The same for 40 JSON records (dynamic Huffman codes).
        let dynamic = "1f8b08000000000002ffa5d5bb4e03311085e157895ca7f0dcc7b4b4f01618844408ec26db44bc3b5b4261593a294ff157df48732b8fe7d3d7f5d297f250b6532dc7f2d4b7feb1aff7cfd7f33e9fd7b77d2cfdfbdad7cba11ed6be6cfda5fc1c6fff539aa542c39667adf3b09559db64d8eaac25d6616cd3d86c18fb344e1fc65325a6c09d581387e268b89450c5a94409a792609c4aabe0542a8a53a91b4ea5cd712ae3c0a9cc12a7b26c389573c5a9dc08a7f2649c2a4870aa50c5a9220ca7caea38554ae054e98953656b3855937ac7ab72c2a95a639c8a059732bd03ca702722c79d480377a248dc89eb9ff3fa05dfbd5a4680090000";
        let bytes: Vec<u8> = (0..dynamic.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&dynamic[i..i + 2], 16).unwrap())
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
        assert_eq!(String::from_utf8(gunzip(&bytes).unwrap()).unwrap(), want);
        // zlib level 0: one stored block.
        let stored = [1, 3, 0, 0xfc, 0xff, b'a', b'b', b'c'];
        assert_eq!(inflate(&stored).unwrap(), b"abc");
        assert!(gunzip(b"not gzip at all, really").is_err());
    }
}
