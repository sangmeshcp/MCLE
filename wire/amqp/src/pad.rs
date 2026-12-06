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
    if count >= want {
        return None;
    }
    let mut list = items.to_vec();
    for index in count..want {
        list.extend_from_slice(default(code, index));
    }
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
    out.extend(&body[end..]);
    Some(out)
}

/// The first bytes a client sent, kept to tell which SDK opened the connection.
pub type Sniff = Arc<Mutex<Vec<u8>>>;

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
            reader: None,
        }
    }

    fn held(&self) -> bool {
        self.begins_in > self.begins_out && !self.closing
    }

    /// Marks whole incoming units as readable, stopping after a client `begin`.
    fn release(&mut self) {
        while !self.held() {
            let rest = &self.rbuf[self.ready..];
            let Some(n) = unit_len(rest) else { return };
            let doff = usize::from(rest.get(4).copied().unwrap_or(2)) * 4;
            if n > 8
                && rest.get(5) == Some(&0)
                && rest.get(doff..n).and_then(performative) == Some(0x11)
            {
                self.begins_in += 1;
            }
            self.ready += n;
        }
    }

    fn sent(&mut self, frame_body: &[u8]) {
        match performative(frame_body) {
            Some(0x11) => self.begins_out += 1,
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
                    self.sent(body);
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

impl<S: AsyncRead + Unpin> AsyncRead for Padded<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        loop {
            this.release();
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
                        let take = new.len().min(SNIFF_BYTES.saturating_sub(s.len()));
                        s.extend_from_slice(&new[..take]);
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
}
