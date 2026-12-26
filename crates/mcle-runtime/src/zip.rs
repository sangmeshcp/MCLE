//! Zip archive reading with a DEFLATE decoder (RFC 1951), following zlib's `puff`.

use std::path::{Component, Path};

#[derive(Debug)]
pub struct Entry {
    pub name: String,
    pub data: Vec<u8>,
    pub mode: Option<u32>,
}

pub fn is_zip(b: &[u8]) -> bool {
    b.starts_with(b"PK\x03\x04") || b.starts_with(b"PK\x05\x06")
}

fn u16_at(b: &[u8], i: usize) -> Result<usize, String> {
    b.get(i..i + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]) as usize)
        .ok_or_else(|| "truncated zip".to_string())
}

fn u32_at(b: &[u8], i: usize) -> Result<usize, String> {
    b.get(i..i + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize)
        .ok_or_else(|| "truncated zip".to_string())
}

/// Lambda's unpacked package limit; used where a cloud documents none.
pub const MAX_UNPACKED: usize = 262_144_000;
/// The largest unpacked size any cloud here accepts (Azure's deployment package).
const MAX_ANY: usize = 1 << 30;
/// No cloud documents a number; far more files than a function's dependencies come to.
const MAX_ENTRIES: usize = 50_000;
/// Prefix of the error for an archive that unpacks to more than the limit.
pub const TOO_LARGE: &str = "zip unpacks to too much";

/// Unpacks every entry and keeps none, so an upload can be refused before it is stored.
pub fn check(b: &[u8], limit: usize) -> Result<(), String> {
    each(b, limit, usize::MAX, |_| true, |_| Ok(()))
}

/// Hands `f` one file at a time, holding no other. Files `wanted` rejects by name are not
/// unpacked, and ones over `max_file` bytes are passed over.
pub fn for_each(
    b: &[u8],
    max_file: usize,
    wanted: impl Fn(&str) -> bool,
    mut f: impl FnMut(Entry),
) -> Result<(), String> {
    each(b, MAX_ANY, max_file, wanted, |e| {
        f(e);
        Ok(())
    })
}

/// Whether an upload is a zip that unpacks past the limit.
pub fn too_large(b: &[u8], limit: usize) -> bool {
    is_zip(b) && check(b, limit).is_err_and(|e| e.starts_with(TOO_LARGE))
}

/// Unpacks one entry at a time, counting what comes out rather than what headers claim.
fn each(
    b: &[u8],
    limit: usize,
    max_file: usize,
    wanted: impl Fn(&str) -> bool,
    mut f: impl FnMut(Entry) -> Result<(), String>,
) -> Result<(), String> {
    let eocd = (0..b.len().saturating_sub(21))
        .rev()
        .take(65_557)
        .find(|&i| b[i..].starts_with(b"PK\x05\x06"))
        .ok_or("not a zip archive")?;
    let count = u16_at(b, eocd + 10)?;
    if count > MAX_ENTRIES {
        return Err(format!("{TOO_LARGE}: more than {MAX_ENTRIES} files"));
    }
    let mut p = u32_at(b, eocd + 16)?;
    let mut left = limit;
    let too_large = || format!("{TOO_LARGE}: more than {limit} bytes");
    for _ in 0..count {
        if !b.get(p..).is_some_and(|s| s.starts_with(b"PK\x01\x02")) {
            return Err("bad central directory".into());
        }
        let made_by = u16_at(b, p + 4)?;
        let method = u16_at(b, p + 10)?;
        let csize = u32_at(b, p + 20)?;
        let usize_ = u32_at(b, p + 24)?;
        let (nlen, xlen, clen) = (u16_at(b, p + 28)?, u16_at(b, p + 30)?, u16_at(b, p + 32)?);
        let attrs = u32_at(b, p + 38)?;
        let local = u32_at(b, p + 42)?;
        if csize == 0xFFFF_FFFF || local == 0xFFFF_FFFF {
            return Err("zip64 archives are not supported".into());
        }
        let name = String::from_utf8_lossy(b.get(p + 46..p + 46 + nlen).ok_or("truncated zip")?)
            .into_owned();
        p += 46 + nlen + xlen + clen;
        if !wanted(&name) {
            continue;
        }
        let start = local + 30 + u16_at(b, local + 26)? + u16_at(b, local + 28)?;
        let raw = b.get(start..start + csize).ok_or("truncated zip")?;
        let cap = left.min(max_file);
        let unpacked = match method {
            0 if raw.len() > cap => Err(TOO_LARGE.to_string()),
            0 => Ok(raw.to_vec()),
            8 => inflate(raw, usize_, cap),
            m => return Err(format!("unsupported zip compression method {m}")),
        };
        let data = match unpacked {
            Ok(data) => data,
            Err(e) if e.starts_with(TOO_LARGE) && max_file < left => continue,
            Err(e) if e.starts_with(TOO_LARGE) => return Err(too_large()),
            Err(e) => return Err(e),
        };
        let mode = (made_by >> 8 == 3)
            .then_some((attrs >> 16) as u32)
            .filter(|m| *m != 0);
        left -= data.len();
        f(Entry { name, data, mode })?;
    }
    Ok(())
}

/// Writes the archive below `dir`, refusing entries that would escape it.
pub fn extract(b: &[u8], dir: &Path) -> Result<(), String> {
    each(
        b,
        MAX_ANY,
        usize::MAX,
        |_| true,
        |e| {
            let rel = Path::new(&e.name);
            if rel
                .components()
                .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
            {
                return Err(format!("unsafe path in zip: {}", e.name));
            }
            let path = dir.join(rel);
            if e.name.ends_with('/') {
                return std::fs::create_dir_all(&path).map_err(|x| x.to_string());
            }
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|x| x.to_string())?;
            }
            std::fs::write(&path, &e.data).map_err(|x| x.to_string())?;
            #[cfg(unix)]
            if let Some(mode) = e.mode {
                use std::os::unix::fs::PermissionsExt;
                let _ =
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode & 0o777));
            }
            Ok(())
        },
    )
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(u32::MAX, |crc, b| {
        (0..8).fold(crc ^ u32::from(*b), |c, _| {
            (c >> 1) ^ (0xedb8_8320 & (c & 1).wrapping_neg())
        })
    })
}

/// Builds an uncompressed archive.
pub fn stored(files: &[(&str, &[u8])]) -> Vec<u8> {
    let (mut out, mut central) = (Vec::new(), Vec::new());
    for (name, data) in files {
        let off = out.len() as u32;
        let n = name.len() as u16;
        let len = data.len() as u32;
        let crc = crc32(data);
        out.extend(b"PK\x03\x04\x14\x00\x00\x00\x00\x00\x00\x00\x00\x00");
        out.extend(crc.to_le_bytes());
        out.extend(len.to_le_bytes());
        out.extend(len.to_le_bytes());
        out.extend(n.to_le_bytes());
        out.extend([0, 0]);
        out.extend(name.as_bytes());
        out.extend(*data);
        central.extend(b"PK\x01\x02\x14\x03\x14\x00\x00\x00\x00\x00\x00\x00\x00\x00");
        central.extend(crc.to_le_bytes());
        central.extend(len.to_le_bytes());
        central.extend(len.to_le_bytes());
        central.extend(n.to_le_bytes());
        central.extend([0, 0, 0, 0, 0, 0, 0, 0]);
        central.extend((0o100755u32 << 16).to_le_bytes());
        central.extend(off.to_le_bytes());
        central.extend(name.as_bytes());
    }
    let cd_off = out.len() as u32;
    let count = files.len() as u16;
    out.extend(&central);
    out.extend(b"PK\x05\x06\x00\x00\x00\x00");
    out.extend(count.to_le_bytes());
    out.extend(count.to_le_bytes());
    out.extend((central.len() as u32).to_le_bytes());
    out.extend(cd_off.to_le_bytes());
    out.extend([0, 0]);
    out
}

struct Bits<'a> {
    src: &'a [u8],
    pos: usize,
    buf: u32,
    cnt: u32,
}

impl Bits<'_> {
    fn bits(&mut self, need: u32) -> Result<u32, String> {
        let mut val = self.buf;
        while self.cnt < need {
            let byte = *self.src.get(self.pos).ok_or("truncated deflate stream")?;
            self.pos += 1;
            val |= (byte as u32) << self.cnt;
            self.cnt += 8;
        }
        self.buf = if need >= 32 { 0 } else { val >> need };
        self.cnt -= need;
        Ok(if need >= 32 {
            val
        } else {
            val & ((1 << need) - 1)
        })
    }
}

struct Huffman {
    count: [u16; 16],
    symbol: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Self {
        let mut count = [0u16; 16];
        for &l in lengths {
            count[l as usize] += 1;
        }
        let mut offs = [0u16; 16];
        for len in 1..15 {
            offs[len + 1] = offs[len] + count[len];
        }
        let mut symbol = vec![0u16; lengths.len()];
        for (sym, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbol[offs[l as usize] as usize] = sym as u16;
                offs[l as usize] += 1;
            }
        }
        Huffman { count, symbol }
    }

    fn decode(&self, s: &mut Bits) -> Result<u16, String> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= s.bits(1)? as i32;
            let count = self.count[len] as i32;
            if code - count < first {
                return self
                    .symbol
                    .get((index + (code - first)) as usize)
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

const LBASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEXT: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DBASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DEXT: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

fn codes(
    s: &mut Bits,
    out: &mut Vec<u8>,
    lit: &Huffman,
    dist: &Huffman,
    limit: usize,
) -> Result<(), String> {
    loop {
        if out.len() > limit {
            return Err(TOO_LARGE.into());
        }
        let sym = lit.decode(s)? as usize;
        match sym {
            0..=255 => out.push(sym as u8),
            256 => return Ok(()),
            _ => {
                let i = sym - 257;
                if i >= 29 {
                    return Err("bad length symbol".into());
                }
                let len = LBASE[i] as usize + s.bits(LEXT[i] as u32)? as usize;
                let d = dist.decode(s)? as usize;
                if d >= 30 {
                    return Err("bad distance symbol".into());
                }
                let back = DBASE[d] as usize + s.bits(DEXT[d] as u32)? as usize;
                if back > out.len() {
                    return Err("distance too far back".into());
                }
                let from = out.len() - back;
                for k in 0..len {
                    out.push(out[from + k]);
                }
            }
        }
    }
}

pub fn inflate(src: &[u8], size_hint: usize, limit: usize) -> Result<Vec<u8>, String> {
    let mut s = Bits {
        src,
        pos: 0,
        buf: 0,
        cnt: 0,
    };
    // The hint comes from the archive's header, which the uploader writes.
    let mut out = Vec::with_capacity(size_hint.min(1 << 20));
    loop {
        let last = s.bits(1)?;
        match s.bits(2)? {
            0 => {
                s.buf = 0;
                s.cnt = 0;
                let p = s.pos;
                let hdr = src.get(p..p + 4).ok_or("truncated stored block")?;
                let len = u16::from_le_bytes([hdr[0], hdr[1]]) as usize;
                if len != !u16::from_le_bytes([hdr[2], hdr[3]]) as usize {
                    return Err("bad stored block length".into());
                }
                out.extend_from_slice(
                    src.get(p + 4..p + 4 + len)
                        .ok_or("truncated stored block")?,
                );
                s.pos = p + 4 + len;
            }
            1 => {
                let mut l = [0u8; 288];
                l[..144].fill(8);
                l[144..256].fill(9);
                l[256..280].fill(7);
                l[280..].fill(8);
                codes(
                    &mut s,
                    &mut out,
                    &Huffman::new(&l),
                    &Huffman::new(&[5u8; 30]),
                    limit,
                )?;
            }
            2 => {
                let nlen = s.bits(5)? as usize + 257;
                let ndist = s.bits(5)? as usize + 1;
                let ncode = s.bits(4)? as usize + 4;
                const ORDER: [usize; 19] = [
                    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                ];
                let mut cl = [0u8; 19];
                for &o in ORDER.iter().take(ncode) {
                    cl[o] = s.bits(3)? as u8;
                }
                let clh = Huffman::new(&cl);
                let mut lengths = vec![0u8; nlen + ndist];
                let mut i = 0;
                while i < nlen + ndist {
                    let sym = clh.decode(&mut s)?;
                    let (val, rep) = match sym {
                        0..=15 => (sym as u8, 1),
                        16 => {
                            let prev = *lengths
                                .get(i.wrapping_sub(1))
                                .ok_or("repeat with no length")?;
                            (prev, 3 + s.bits(2)? as usize)
                        }
                        17 => (0, 3 + s.bits(3)? as usize),
                        _ => (0, 11 + s.bits(7)? as usize),
                    };
                    if i + rep > nlen + ndist {
                        return Err("too many code lengths".into());
                    }
                    lengths[i..i + rep].fill(val);
                    i += rep;
                }
                let lit = Huffman::new(&lengths[..nlen]);
                let dist = Huffman::new(&lengths[nlen..]);
                codes(&mut s, &mut out, &lit, &dist, limit)?;
            }
            _ => return Err("bad block type".into()),
        }
        if out.len() > limit {
            return Err(TOO_LARGE.into());
        }
        if last == 1 {
            return Ok(out);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn inflates_fixed_and_stored_blocks() {
        let mut want = b"hello hello hello world ".repeat(20);
        want.extend(0..=255u8);
        let packed = unhex("cb48cdc9c957c84022cbf38b7252504446c587ae38032313330b2b1b3b072717370f2f1fbf80a090b088a898b884a494b48cac9cbc82a292b28aaa9aba86a696b68eae9ebe81a191b189a999b985a595b58dad9dbd83a393b38bab9bbb87a797b78faf9f7f4060507048685878446454744c6c5c7c426252724a6a5a7a466656764e6e5e7e4161517149695979456555754d6d5d7d436353734b6b5b7b476757774f6f5fff848993264f993a6dfa8c99b366cf993b6ffe82858b162f59ba6cf98a95ab56af59bb6efd868d9b366fd9ba6dfb8e9dbb76efd9bb6fff8183870e1f397aecf88993a74e9f397beefc858b972e5fb97aedfa8d9bb76edfb97beffe83878f1e3f79faecf98b97af5ebf79fbeefd878f9f3e7ff9faedfb8f9fbf7efff9fbef3f00");
        assert_eq!(inflate(&packed, 0, want.len()).unwrap(), want);
        let over = inflate(&packed, 0, want.len() - 1).unwrap_err();
        assert_eq!(over, TOO_LARGE);
        assert_eq!(inflate(&unhex("010300fcff616263"), 0, 3).unwrap(), b"abc");
        assert!(inflate(&packed[..20], 0, 1 << 20).is_err());
    }

    #[test]
    fn refuses_escaping_paths() {
        let z = super::stored(&[("../x", b"no")]);
        let dir = std::env::temp_dir().join(format!("mcle-zip-test-{}", std::process::id()));
        assert!(extract(&z, &dir).unwrap_err().contains("unsafe path"));
    }

    #[test]
    fn for_each_unpacks_only_wanted_files_of_bounded_size() {
        let z = super::stored(&[("a.js", b"12"), ("big.js", b"12345"), ("c.bin", b"1")]);
        let mut seen = Vec::new();
        for_each(&z, 4, |n| n.ends_with(".js"), |e| seen.push(e.name)).unwrap();
        assert_eq!(seen, ["a.js"]);
    }

    #[test]
    fn the_unpacked_size_and_entry_count_are_capped() {
        let z = super::stored(&[("a", &[0; 6]), ("b", &[0; 6])]);
        assert!(check(&z, 12).is_ok());
        assert!(check(&z, 11).unwrap_err().starts_with(TOO_LARGE));
        let names: Vec<String> = (0..=MAX_ENTRIES).map(|i| i.to_string()).collect();
        let files: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &[][..])).collect();
        assert!(check(&super::stored(&files), 1)
            .unwrap_err()
            .starts_with(TOO_LARGE));
    }
}
