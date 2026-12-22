use mcle_sdk::IdGen;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug)]
pub struct SeededIds {
    start: u64,
    drawn: AtomicU64,
}

impl SeededIds {
    pub fn new(seed: u64) -> Self {
        SeededIds {
            start: seed ^ 0x5EED_5EED_5EED_5EED,
            drawn: AtomicU64::new(0),
        }
    }

    /// How many values have been drawn from the sequence.
    pub fn position(&self) -> u64 {
        self.drawn.load(Ordering::Relaxed)
    }

    /// Skips forward so that nothing before `position` is drawn again; never goes back.
    pub fn advance_to(&self, position: u64) {
        self.drawn.fetch_max(position, Ordering::Relaxed);
    }
}

impl IdGen for SeededIds {
    fn next_u64(&self) -> u64 {
        let n = self.drawn.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let mut z = self
            .start
            .wrapping_add(n.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn deterministic() {
        let a = SeededIds::new(42);
        let b = SeededIds::new(42);
        assert_eq!(a.uuid(), b.uuid());
        assert_eq!(a.hex(8), b.hex(8));
        assert_ne!(SeededIds::new(1).uuid(), SeededIds::new(2).uuid());
        assert_eq!(a.uuid().get_version_num(), 4);
        let c = SeededIds::new(42);
        c.advance_to(a.position());
        c.advance_to(0);
        assert_eq!(c.next_u64(), a.next_u64());
    }
}
