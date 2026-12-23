use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// Field counts of AMQP 1.0 performatives and SASL frames by descriptor code.
fn fields(code: u64) -> Option<usize> {
    Some(match code {
        0x10 => 10, // open
        0x11 => 8,  // begin
        0x12 => 14, // attach
        0x13 => 11, // flow
        0x14 => 11, // transfer
        0x15 => 6,  // disposition
        0x16 => 3,  // detach
        0x17 => 1,  // end
        0x18 => 1,  // close
        0x40 => 1,  // sasl-mechanisms
        0x41 => 3,  // sasl-init
        0x42 => 1,  // sasl-challenge
        0x43 => 1,  // sasl-response
        0x44 => 2,  // sasl-outcome
        _ => return None,
    })
}

/// The encoded default of an omitted field, so position-reading clients see a value, not null.
fn default(code: u64, index: usize) -> &'static [u8] {
    const UINT_MAX: &[u8] = &[0x70, 0xff, 0xff, 0xff, 0xff];
    const FALSE: &[u8] = &[0x42];
    match (code, index) {
        (0x10, 2) | (0x11, 4) => UINT_MAX,
        (0x10, 3) => &[0x60, 0xff, 0xff],
        (0x12, 3) => &[0x50, 0x02],
        (0x12, 4) => &[0x50, 0x00],
        (0x12, 10) | (0x13, 9) | (0x14, 5 | 8 | 10) | (0x15, 3 | 5) | (0x16, 1) => FALSE,
        _ => &[0x40],
    }
}

const LOCK_MARKER: &[u8] = b"\xa3\x10x-opt-lock-token\x98";

/// The lock token a Service Bus delivery carries in its delivery annotations. It becomes the
/// transfer's delivery tag, which clients read as the lock token.
fn lock_token(payload: &[u8]) -> Option<&[u8]> {
    let head = &payload[..payload.len().min(256)];
    let at = head
        .windows(LOCK_MARKER.len())
        .position(|w| w == LOCK_MARKER)?;
    payload.get(at + LOCK_MARKER.len()..at + LOCK_MARKER.len() + 16)
}

/// Values inside one another. The codec decodes and drops them recursively.
const MAX_DEPTH: usize = 64;
/// Values in one frame or message. The codec allows 65,536 per list, and a few bytes can claim
/// that many nulls in each of many arrays.
const MAX_VALUES: u64 = 1 << 20;
/// The most payload held while a split transfer is completed, over the largest message size.
const MAX_SPLIT: usize = 128 << 20;

/// Whether the codec must not see the encoded values in `b`: they nest past `MAX_DEPTH`, claim
/// more bytes or items than there are, or come to more than `MAX_VALUES`. The codec reserves
/// memory for a claimed length before reading it. The walk is iterative.
pub(crate) fn refused(b: &[u8]) -> bool {
    // The open compounds: items left, and the constructor an array's items share.
    let mut open: Vec<(u64, Option<u8>)> = Vec::new();
    let mut at = 0;
    let mut values = 0u64;
    loop {
        let shared = open.last().and_then(|(_, c)| *c);
        let code = match shared {
            Some(c) => c,
            None => {
                let Some(c) = b.get(at) else {
                    return !open.is_empty();
                };
                at += 1;
                *c
            }
        };
        let byte = |i: usize| b.get(i).map(|x| u64::from(*x));
        let word = |i: usize| {
            let w = b.get(i..i + 4)?;
            Some(u64::from(u32::from_be_bytes(w.try_into().ok()?)))
        };
        values += 1;
        if values > MAX_VALUES {
            return true;
        }
        let width = match code {
            0x00 => {
                open.push((2, None));
                if open.len() > MAX_DEPTH {
                    return true;
                }
                continue;
            }
            0xc0 | 0xc1 | 0xd0 | 0xd1 | 0xe0 | 0xf0 => {
                let wide = code & 0xf0 == 0xd0 || code == 0xf0;
                let field = if wide { 4 } else { 1 };
                let read = |i: usize| if wide { word(i) } else { byte(i) };
                let (Some(size), Some(count)) = (read(at), read(at + field)) else {
                    return true;
                };
                // The size covers the count, and every item takes a byte or counts as one.
                let left = (b.len() - at - field) as u64;
                if size < field as u64 || size > left || count > size {
                    return true;
                }
                at += 2 * field;
                let mut item = None;
                if code >= 0xe0 {
                    let Some(&c) = b.get(at) else { return true };
                    // Arrays of described values are not used by any client, and would
                    // hide their nesting from this walk.
                    if c == 0x00 {
                        return true;
                    }
                    at += 1;
                    item = Some(c);
                }
                if count > 0 {
                    // Items with no bytes of their own need no walking.
                    if item.is_some_and(|c| c & 0xf0 == 0x40) {
                        values += count;
                        if values > MAX_VALUES {
                            return true;
                        }
                    } else {
                        open.push((count, item));
                        if open.len() > MAX_DEPTH {
                            return true;
                        }
                        continue;
                    }
                }
                0
            }
            _ => match code >> 4 {
                0x4 => 0,
                0x5 => 1,
                0x6 => 2,
                0x7 => 4,
                0x8 => 8,
                0x9 => 16,
                0xa => match byte(at) {
                    Some(n) => 1 + n as usize,
                    None => return true,
                },
                0xb => match word(at) {
                    Some(n) => 4 + n as usize,
                    None => return true,
                },
                _ => return true,
            },
        };
        at = at.saturating_add(width);
        if at > b.len() {
            return true;
        }
        while let Some(top) = open.last_mut() {
            top.0 -= 1;
            if top.0 > 0 {
                break;
            }
            open.pop();
        }
    }
}

/// Encoded length of the AMQP value at the start of `b`.
fn value_len(b: &[u8]) -> Option<usize> {
    value_len_at(b, 0)
}

fn value_len_at(b: &[u8], depth: usize) -> Option<usize> {
    if depth > MAX_DEPTH {
        return None;
    }
    let c = *b.first()?;
    let n = match c {
        0x00 => {
            let d = value_len_at(b.get(1..)?, depth + 1)?;
            return Some(1 + d + value_len_at(b.get(1 + d..)?, depth + 1)?);
        }
        0x40..=0x45 => 1,
        0x50..=0x56 => 2,
        0x60 | 0x61 => 3,
        0x70..=0x74 => 5,
        0x80..=0x84 => 9,
        0x94 => 17,
        0x98 => 17,
        0xa0 | 0xa1 | 0xa3 | 0xc0 | 0xc1 | 0xe0 => 2 + usize::from(*b.get(1)?),
        0xb0 | 0xb1 | 0xb3 | 0xd0 | 0xd1 | 0xf0 => {
            5 + u32::from_be_bytes(b.get(1..5)?.try_into().ok()?) as usize
        }
        _ => return None,
    };
    (b.len() >= n).then_some(n)
}

/// Byte range of field `index` in an encoded list body.
fn field_span(list: &[u8], index: usize) -> Option<(usize, usize)> {
    let mut at = 0;
    for _ in 0..index {
        at += value_len(list.get(at..)?)?;
    }
    Some((at, at + value_len(list.get(at..)?)?))
}

/// Rewrites one frame body (after the 8-byte frame header) so its performative list has every field.
pub fn pad(body: &[u8]) -> Option<Vec<u8>> {
    if body.first() != Some(&0x00) {
        return None;
    }
    let (code, mut i) = match body.get(1)? {
        0x53 => (u64::from(*body.get(2)?), 3),
        0x80 => (u64::from_be_bytes(body.get(2..10)?.try_into().ok()?), 10),
        _ => return None,
    };
    let want = fields(code)?;
    let desc = &body[..i];
    let (count, items, end) = match body.get(i)? {
        0x45 => {
            i += 1;
            (0usize, &body[i..i], i)
        }
        0xc0 => {
            let size = usize::from(*body.get(i + 1)?);
            let count = usize::from(*body.get(i + 2)?);
            let start = i + 3;
            let end = i + 2 + size;
            (count, body.get(start..end)?, end)
        }
        0xd0 => {
            let size = u32::from_be_bytes(body.get(i + 1..i + 5)?.try_into().ok()?) as usize;
            let count = u32::from_be_bytes(body.get(i + 5..i + 9)?.try_into().ok()?) as usize;
            let start = i + 9;
            let end = i + 5 + size;
            (count, body.get(start..end)?, end)
        }
        _ => return None,
    };
    let tag = if code == 0x14 {
        lock_token(&body[end..])
    } else {
        None
    };
    let header = if code == 0x14 {
        full_header(&body[end..])
    } else {
        None
    };
    if count >= want && tag.is_none() && header.is_none() {
        return None;
    }
    let mut list = items.to_vec();
    for index in count..want {
        list.extend_from_slice(default(code, index));
    }
    if let Some(token) = tag {
        let (a, b) = field_span(&list, 2)?;
        let mut enc = vec![0xa0, 16];
        enc.extend_from_slice(token);
        list.splice(a..b, enc);
    }
    let want = want.max(count);
    let mut out = desc.to_vec();
    if list.len() < 255 {
        out.push(0xc0);
        out.push((list.len() + 1) as u8);
        out.push(want as u8);
    } else {
        out.push(0xd0);
        out.extend(((list.len() + 4) as u32).to_be_bytes());
        out.extend((want as u32).to_be_bytes());
    }
    out.extend(list);
    match header {
        Some((section, used)) => {
            out.extend(section);
            out.extend(&body[end + used..]);
        }
        None => out.extend(&body[end..]),
    }
    Some(out)
}

/// A message's header section with all five fields, when the payload starts with a shorter
/// one; clients read the delivery count by position. Returns the section and the bytes it
/// replaces.
fn full_header(payload: &[u8]) -> Option<(Vec<u8>, usize)> {
    if payload.get(..3)? != [0x00, 0x53, 0x70] {
        return None;
    }
    let (count, items, used) = match payload.get(3)? {
        0x45 => (0, &payload[4..4], 4),
        0xc0 => {
            let size = usize::from(*payload.get(4)?);
            (
                usize::from(*payload.get(5)?),
                payload.get(6..5 + size)?,
                5 + size,
            )
        }
        _ => return None,
    };
    if count >= 5 {
        return None;
    }
    const DEFAULTS: [&[u8]; 5] = [&[0x42], &[0x50, 0x04], &[0x40], &[0x42], &[0x43]];
    let mut list = items.to_vec();
    for d in &DEFAULTS[count..] {
        list.extend_from_slice(d);
    }
    let mut out = vec![0x00, 0x53, 0x70, 0xc0, (list.len() + 1) as u8, 5];
    out.extend(list);
    Some((out, used))
}

/// What the server has seen of a connection's incoming bytes.
#[derive(Debug, Default)]
pub struct Seen {
    /// The first bytes the client sent, which name the SDK that opened the connection.
    pub bytes: Vec<u8>,
    /// Names of links the client attached with sender settle mode `settled`.
    pub presettled: std::collections::HashSet<String>,
    /// Deliveries the client has settled with an outcome, as read off the wire.
    pub settling: u64,
    /// Of those, the ones the broker has applied.
    pub settled: u64,
}

pub type Sniff = Arc<Mutex<Seen>>;

/// Offset, within an attach body, of the receiver-settle-mode byte when a client sender asks
/// for mode `second`. Event Hubs and Service Bus settle these deliveries at once, and
/// clients ignore the unsettled dispositions mode `second` produces.
fn sender_second_mode(body: &[u8]) -> Option<usize> {
    let i = match body.get(1)? {
        0x53 => 3,
        _ => 10,
    };
    let start = match body.get(i)? {
        0xc0 => i + 3,
        0xd0 => i + 9,
        _ => return None,
    };
    let list = body.get(start..)?;
    let (role, _) = field_span(list, 2)?;
    let (mode, _) = field_span(list, 4)?;
    let sender = list.get(role) == Some(&0x42) || list.get(role..role + 2) == Some(&[0x56, 0x00]);
    (sender && list.get(mode..mode + 2) == Some(&[0x50, 0x01])).then_some(start + mode + 1)
}

/// The encoded list of a performative body: where it starts.
fn list_start(body: &[u8]) -> Option<usize> {
    let i = match body.get(1)? {
        0x53 => 3,
        _ => 10,
    };
    match body.get(i)? {
        0xc0 => Some(i + 3),
        0xd0 => Some(i + 9),
        _ => None,
    }
}

fn is_true(b: &[u8]) -> bool {
    b.first() == Some(&0x41) || b.get(..2) == Some(&[0x56, 0x01])
}

fn begin_remote_channel(body: &[u8]) -> Option<u16> {
    let list = body.get(list_start(body)?..)?;
    let (a, _) = field_span(list, 0)?;
    match list.get(a)? {
        0x60 => Some(u16::from_be_bytes(list.get(a + 1..a + 3)?.try_into().ok()?)),
        _ => None,
    }
}

/// For a receiver's unsettled disposition with a terminal state (receiver settle mode
/// `second`): the offset of its `settled` field, and the settled disposition the sender
/// answers with. The library does not always send that answer itself.
fn unsettled_terminal(body: &[u8]) -> Option<(usize, Vec<u8>)> {
    let start = list_start(body)?;
    let list = body.get(start..)?;
    let span = |i| field_span(list, i).map(|(a, b)| &list[a..b]);
    if !is_true(span(0)?) {
        return None;
    }
    let (settled_at, _) = field_span(list, 3)?;
    let settled = span(3)?;
    if is_true(settled) || !matches!(settled.first(), Some(0x40 | 0x42 | 0x56)) {
        return None;
    }
    let state = span(4)?;
    if state.first() != Some(&0x00) {
        return None;
    }
    let mut items = vec![0x42];
    items.extend_from_slice(span(1)?);
    items.extend_from_slice(span(2)?);
    items.push(0x41);
    // A rejection echoed with its error reads as a failed settlement; echo it bare.
    if state.get(..3) == Some(&[0x00, 0x53, 0x25]) {
        items.extend_from_slice(&[0x00, 0x53, 0x25, 0x45]);
    } else {
        items.extend_from_slice(state);
    }
    items.push(0x42);
    let mut out = vec![0x00, 0x53, 0x15, 0xc0, (items.len() + 1) as u8, 6];
    out.extend(items);
    Some((start + settled_at, out))
}

fn uint(b: &[u8]) -> Option<u64> {
    match *b.first()? {
        0x43 | 0x44 => Some(0),
        0x52 | 0x53 => Some(u64::from(*b.get(1)?)),
        0x70 => Some(u64::from(u32::from_be_bytes(b.get(1..5)?.try_into().ok()?))),
        _ => None,
    }
}

/// How many deliveries a receiver's disposition gives an outcome for.
fn receiver_outcomes(body: &[u8]) -> u64 {
    let count = || {
        let list = body.get(list_start(body)?..)?;
        let span = |i| field_span(list, i).map(|(a, b)| &list[a..b]);
        if !is_true(span(0)?) || span(4)?.first() != Some(&0x00) {
            return None;
        }
        let first = uint(span(1)?)?;
        let last = span(2).and_then(uint).unwrap_or(first);
        Some(last.saturating_sub(first) + 1)
    };
    count().unwrap_or(0)
}

/// An AMQP frame on `channel` carrying `body`.
fn frame(channel: u16, body: &[u8]) -> Vec<u8> {
    let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    out.extend([2, 0]);
    out.extend(channel.to_be_bytes());
    out.extend_from_slice(body);
    out
}

/// The link name and sender settle mode of an incoming attach.
fn attach_settle_mode(body: &[u8]) -> Option<(String, Option<u8>)> {
    let i = match body.get(1)? {
        0x53 => 3,
        _ => 10,
    };
    let start = match body.get(i)? {
        0xc0 => i + 3,
        0xd0 => i + 9,
        _ => return None,
    };
    let list = body.get(start..)?;
    let (a, b) = field_span(list, 0)?;
    let name = match list.get(a)? {
        0xa1 => String::from_utf8_lossy(list.get(a + 2..b)?).to_string(),
        0xb1 => String::from_utf8_lossy(list.get(a + 5..b)?).to_string(),
        _ => return None,
    };
    let mode = field_span(list, 3)
        .and_then(|(c, _)| (list.get(c) == Some(&0x50)).then(|| list.get(c + 1).copied()))
        .flatten();
    Some((name, mode))
}

const SNIFF_BYTES: usize = 4096;

/// The performative code of a frame body, if it is an AMQP performative.
fn performative(body: &[u8]) -> Option<u64> {
    match (body.first()?, body.get(1)?) {
        (0x00, 0x53) => Some(u64::from(*body.get(2)?)),
        (0x00, 0x80) => Some(u64::from_be_bytes(body.get(2..10)?.try_into().ok()?)),
        _ => None,
    }
}

/// Length of the protocol header or frame at the start of `b`, once all of it is there.
fn unit_len(b: &[u8]) -> Option<usize> {
    if b.len() >= 4 && &b[..4] == b"AMQP" {
        return (b.len() >= 8).then_some(8);
    }
    let size = u32::from_be_bytes(b.get(..4)?.try_into().ok()?) as usize;
    (b.len() >= size.max(8)).then_some(size.max(8))
}

/// A stream whose outgoing AMQP frames carry complete performative field lists. Some clients
/// read performative fields by position and fail on the shortened lists AMQP allows.
///
/// Incoming frames after a client `begin` are held until the server has answered it: clients
/// pipeline `attach` behind `begin`, and the acceptor rejects an attach for a session it has
/// not accepted yet.
#[derive(Debug)]
pub struct Padded<S> {
    inner: S,
    sniff: Sniff,
    pending: Vec<u8>,
    out: Vec<u8>,
    rbuf: Vec<u8>,
    ready: usize,
    eof: bool,
    begins_in: usize,
    begins_out: usize,
    closing: bool,
    /// The server's channel for each client channel, from the server's `begin` replies.
    channels: std::collections::HashMap<u16, u16>,
    /// Payload so far of each unfinished transfer, by channel and link handle.
    split: std::collections::HashMap<(u16, u64), Vec<u8>>,
    reader: Option<Waker>,
}

impl<S> Padded<S> {
    /// `prefix` holds bytes already read from `inner`, replayed before it.
    pub fn new(inner: S, prefix: Vec<u8>, sniff: Sniff) -> Self {
        Padded {
            inner,
            sniff,
            pending: Vec::new(),
            out: Vec::new(),
            rbuf: prefix,
            ready: 0,
            eof: false,
            begins_in: 0,
            begins_out: 0,
            closing: false,
            channels: std::collections::HashMap::new(),
            split: std::collections::HashMap::new(),
            reader: None,
        }
    }

    fn held(&self) -> bool {
        self.begins_in > self.begins_out && !self.closing
    }

    /// Whether an incoming frame body may reach the codec: neither it nor the message it
    /// completes nests too deeply.
    fn admit(&mut self, channel: u16, body: &[u8]) -> bool {
        if performative(body) != Some(0x14) {
            return !refused(body);
        }
        let Some(end) = value_len(body) else {
            return false;
        };
        let (head, payload) = body.split_at(end);
        let field = |i| {
            let list = head.get(list_start(head)?..)?;
            field_span(list, i).map(|(a, b)| &list[a..b])
        };
        let key = (channel, field(0).and_then(uint).unwrap_or(0));
        let mut message = self.split.remove(&key).unwrap_or_default();
        message.extend_from_slice(payload);
        if refused(head) {
            return false;
        }
        // An aborted transfer's payload is thrown away, and may stop mid-value.
        if field(9).is_some_and(is_true) {
            return true;
        }
        if field(5).is_some_and(is_true) {
            self.split.insert(key, message);
            return self.split.values().map(Vec::len).sum::<usize>() <= MAX_SPLIT;
        }
        !refused(&message)
    }

    /// Marks whole incoming units as readable, stopping after a client `begin`.
    fn release(&mut self) {
        while !self.held() {
            let rest = &self.rbuf[self.ready..];
            let size = rest.get(..4).and_then(|s| s.try_into().ok());
            if !rest.starts_with(b"AMQP")
                && size.is_some_and(|s| u32::from_be_bytes(s) as usize > MAX_SPLIT)
            {
                // A frame this large would only be buffered to be refused.
                self.rbuf.truncate(self.ready);
                self.eof = true;
                return;
            }
            let Some(n) = unit_len(rest) else { return };
            let doff = usize::from(rest.get(4).copied().unwrap_or(2)) * 4;
            if n > 8 && !rest.starts_with(b"AMQP") {
                let channel = u16::from_be_bytes([rest[6], rest[7]]);
                let body = self.rbuf[self.ready..self.ready + n]
                    .get(doff..)
                    .unwrap_or_default()
                    .to_vec();
                if !body.is_empty() && !self.admit(channel, &body) {
                    // Drop the connection before the codec sees the frame.
                    self.rbuf.truncate(self.ready);
                    self.eof = true;
                    return;
                }
            }
            let rest = &self.rbuf[self.ready..];
            if n > 8 && rest.get(5) == Some(&0) {
                let body = rest.get(doff..n).unwrap_or_default();
                match performative(body) {
                    Some(0x11) => self.begins_in += 1,
                    Some(0x15) => {
                        let channel = u16::from_be_bytes([rest[6], rest[7]]);
                        if let Ok(mut seen) = self.sniff.lock() {
                            seen.settling += receiver_outcomes(body);
                        }
                        if let Some((at, echo)) = unsettled_terminal(body) {
                            let abs = self.ready + doff + at;
                            if self.rbuf[abs] == 0x56 {
                                self.rbuf[abs + 1] = 0x01;
                            } else {
                                self.rbuf[abs] = 0x41;
                            }
                            if let Some(ours) = self.channels.get(&channel) {
                                self.out.extend(frame(*ours, &echo));
                            }
                        }
                    }
                    Some(0x12) => {
                        if let (Some((name, Some(1))), Ok(mut seen)) =
                            (attach_settle_mode(body), self.sniff.lock())
                        {
                            seen.presettled.insert(name);
                        }
                        if let Some(at) = sender_second_mode(body) {
                            let abs = self.ready + doff + at;
                            self.rbuf[abs] = 0x00;
                        }
                    }
                    _ => {}
                }
            }
            self.ready += n;
        }
    }

    fn sent(&mut self, channel: u16, frame_body: &[u8]) {
        match performative(frame_body) {
            Some(0x11) => {
                self.begins_out += 1;
                if let Some(remote) = begin_remote_channel(frame_body) {
                    self.channels.insert(remote, channel);
                }
            }
            Some(0x17 | 0x18) => self.closing = true,
            _ => return,
        }
        if let Some(w) = self.reader.take() {
            w.wake();
        }
    }

    fn drain(&mut self) {
        loop {
            if self.pending.len() >= 8 && &self.pending[..4] == b"AMQP" {
                self.out.extend(self.pending.drain(..8));
                continue;
            }
            if self.pending.len() < 8 {
                return;
            }
            let size = u32::from_be_bytes([
                self.pending[0],
                self.pending[1],
                self.pending[2],
                self.pending[3],
            ]) as usize;
            if size < 8 || self.pending.len() < size {
                if size < 8 {
                    self.out.append(&mut self.pending);
                }
                return;
            }
            let frame: Vec<u8> = self.pending.drain(..size).collect();
            let doff = usize::from(frame[4]) * 4;
            if frame[5] == 0 {
                if let Some(body) = frame.get(doff..) {
                    self.sent(u16::from_be_bytes([frame[6], frame[7]]), body);
                }
            }
            match frame.get(doff..).and_then(pad) {
                Some(body) => {
                    self.out.extend(((doff + body.len()) as u32).to_be_bytes());
                    self.out.extend(&frame[4..doff]);
                    self.out.extend(body);
                }
                None => self.out.extend(frame),
            }
        }
    }

    fn flush_out(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>>
    where
        S: AsyncWrite + Unpin,
    {
        while !self.out.is_empty() {
            match Pin::new(&mut self.inner).poll_write(cx, &self.out) {
                Poll::Ready(Ok(0)) => return Poll::Ready(Err(io::ErrorKind::WriteZero.into())),
                Poll::Ready(Ok(n)) => {
                    self.out.drain(..n);
                }
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Pending => return Poll::Pending,
            }
        }
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for Padded<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        loop {
            this.release();
            if let Poll::Ready(Err(e)) = this.flush_out(cx) {
                return Poll::Ready(Err(e));
            }
            if this.ready > 0 {
                let n = this.ready.min(buf.remaining());
                buf.put_slice(&this.rbuf[..n]);
                this.rbuf.drain(..n);
                this.ready -= n;
                return Poll::Ready(Ok(()));
            }
            if this.eof {
                let n = this.rbuf.len().min(buf.remaining());
                buf.put_slice(&this.rbuf[..n]);
                this.rbuf.drain(..n);
                return Poll::Ready(Ok(()));
            }
            if this.held() {
                this.reader = Some(cx.waker().clone());
                if !this.held() {
                    continue;
                }
                return Poll::Pending;
            }
            let mut tmp = [0u8; 8192];
            let mut rb = ReadBuf::new(&mut tmp);
            match Pin::new(&mut this.inner).poll_read(cx, &mut rb) {
                Poll::Ready(Ok(())) => {
                    let new = rb.filled();
                    if new.is_empty() {
                        this.eof = true;
                        continue;
                    }
                    if let Ok(mut s) = this.sniff.lock() {
                        let take = new.len().min(SNIFF_BYTES.saturating_sub(s.bytes.len()));
                        s.bytes.extend_from_slice(&new[..take]);
                    }
                    this.rbuf.extend_from_slice(new);
                }
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Padded<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if let Poll::Ready(Err(e)) = self.flush_out(cx) {
            return Poll::Ready(Err(e));
        }
        self.pending.extend_from_slice(buf);
        self.drain();
        let _ = self.flush_out(cx);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.flush_out(cx) {
            Poll::Ready(Ok(())) => Pin::new(&mut self.inner).poll_flush(cx),
            other => other,
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.flush_out(cx) {
            Poll::Ready(Ok(())) => Pin::new(&mut self.inner).poll_shutdown(cx),
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn counts_receiver_outcomes() {
        // disposition: role receiver, first 2, last 4, settled, accepted.
        let ranged = [
            0x00, 0x53, 0x15, 0xc0, 0x0b, 0x05, 0x41, 0x52, 0x02, 0x52, 0x04, 0x41, 0x00, 0x53,
            0x24, 0x45,
        ];
        assert_eq!(receiver_outcomes(&ranged), 3);
        // first 7, last null, unsettled (`0x56 0x00`), accepted.
        let single = [
            0x00, 0x53, 0x15, 0xc0, 0x0b, 0x05, 0x41, 0x52, 0x07, 0x40, 0x56, 0x00, 0x00, 0x53,
            0x24, 0x45,
        ];
        assert_eq!(receiver_outcomes(&single), 1);
        // A sender's disposition and one without a state count nothing.
        let sender = [
            0x00, 0x53, 0x15, 0xc0, 0x0a, 0x05, 0x42, 0x43, 0x40, 0x41, 0x00, 0x53, 0x24, 0x45,
        ];
        assert_eq!(receiver_outcomes(&sender), 0);
        let stateless = [
            0x00, 0x53, 0x15, 0xc0, 0x06, 0x05, 0x41, 0x43, 0x40, 0x41, 0x40,
        ];
        assert_eq!(receiver_outcomes(&stateless), 0);
    }

    #[test]
    fn pads_begin_with_defaults() {
        // begin: remote-channel 1, next-outgoing-id 0, windows 2048; handle-max and the rest left off.
        let body = [
            0x00, 0x53, 0x11, 0xc0, 0x0f, 0x04, 0x60, 0x00, 0x01, 0x43, 0x70, 0x00, 0x00, 0x08,
            0x00, 0x70, 0x00, 0x00, 0x08, 0x00,
        ];
        let out = pad(&body).unwrap();
        assert_eq!(out[5], 8);
        let fields = &out[6..];
        assert_eq!(&fields[14..19], &[0x70, 0xff, 0xff, 0xff, 0xff]);
        assert_eq!(&fields[19..], &[0x40, 0x40, 0x40]);
        assert_eq!(usize::from(out[4]), fields.len() + 1);
    }

    #[test]
    fn leaves_full_lists_and_other_bodies_alone() {
        assert!(pad(&[0x00, 0x53, 0x18, 0xc0, 0x02, 0x01, 0x40]).is_none());
        assert!(pad(&[0x00, 0x53, 0x75, 0xa0, 0x00]).is_none());
    }

    #[test]
    fn unit_lengths() {
        assert_eq!(unit_len(b"AMQP\x00\x01\x00\x00rest"), Some(8));
        assert_eq!(unit_len(b"AMQP\x00"), None);
        assert_eq!(unit_len(&[0, 0, 0, 12, 2, 0, 0, 0, 1, 2, 3, 4]), Some(12));
        assert_eq!(unit_len(&[0, 0, 0, 12, 2, 0, 0, 0]), None);
    }

    #[test]
    fn nesting_is_measured_without_recursion() {
        // list32 of one item, `n` times around a null.
        let nest = |n: usize| {
            let mut head = Vec::new();
            for i in (0..n).rev() {
                head.push(0xd0);
                head.extend(((i * 9 + 5) as u32).to_be_bytes());
                head.extend(1u32.to_be_bytes());
            }
            head.push(0x40);
            head
        };
        assert!(!refused(&nest(64)));
        assert!(refused(&nest(100_000)));
        assert!(refused(&vec![0x00; 100_000]));
        assert_eq!(value_len(&vec![0x00; 100_000]), None);
        // A list, a map and an array side by side.
        assert!(!refused(&[
            0xc0, 0x04, 0x02, 0x41, 0x52, 0x07, 0xc1, 0x01, 0x00, 0xe0, 0x04, 0x02, 0x52, 0x01,
            0x02
        ]));
    }

    #[test]
    fn claimed_lengths_and_counts_must_be_there() {
        let huge = i32::MAX.to_be_bytes();
        let wide = |code: u8, size: [u8; 4], count: [u8; 4], rest: &[u8]| {
            [&[code][..], &size, &count, rest].concat()
        };
        let small = 5u32.to_be_bytes();
        // Strings, binaries and symbols; then lists, maps and arrays of nulls.
        for code in [0xb0, 0xb1, 0xb3] {
            assert!(refused(&[&[code][..], &huge, b"ab"].concat()), "{code:x}");
        }
        for code in [0xd0, 0xd1, 0xf0] {
            assert!(refused(&wide(code, small, huge, &[0x40])), "{code:x} count");
            assert!(refused(&wide(code, huge, huge, &[0x40])), "{code:x} size");
            assert!(refused(&wide(code, [0; 4], [0; 4], &[0x40])), "{code:x}");
        }
        for code in [0xc0, 0xc1, 0xe0] {
            assert!(refused(&[code, 0xff, 0xff, 0x40]), "{code:x}");
            assert!(
                refused(&[code, 0x00, 0x00]),
                "{code:x} no room for the count"
            );
        }
        // A string cut short, and a list missing an item.
        assert!(refused(&[0xa1, 0x05, b'a']));
        assert!(refused(&[0xc0, 0x02, 0x02, 0x40]));
        // Many arrays, each claiming as many nulls as the codec allows in one.
        let count = 65_536u32;
        let mut nulls = wide(
            0xf0,
            (count + 5).to_be_bytes(),
            count.to_be_bytes(),
            &[0x40],
        );
        nulls.extend(vec![0x40; count as usize]);
        assert!(!refused(&nulls));
        assert!(refused(&nulls.repeat(17)));
    }

    #[test]
    fn an_oversized_frame_closes_the_stream() {
        let mut p = Padded::new((), u32::MAX.to_be_bytes().to_vec(), Sniff::default());
        p.release();
        assert!(p.eof && p.ready == 0 && p.rbuf.is_empty());
    }
}
