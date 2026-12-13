//! A queue of samples with one writer and one reader, for handing audio between a sound
//! card's callback and an ordinary thread. Neither side ever waits, locks or allocates:
//! the callback must not be kept waiting. A full queue refuses what does not fit.
//!
//! Samples are kept as the bits of an `f32` in atomics, which keeps this free of `unsafe`
//! at the cost of nothing measurable.

use std::sync::{
    atomic::{AtomicU32, AtomicUsize, Ordering},
    Arc,
};

struct Ring {
    slots: Box<[AtomicU32]>,
    /// Samples ever written and ever read. They only grow (and wrap together).
    written: AtomicUsize,
    read: AtomicUsize,
}

impl Ring {
    fn len(&self) -> usize {
        self.written
            .load(Ordering::Acquire)
            .wrapping_sub(self.read.load(Ordering::Acquire))
    }
}

pub(crate) struct Producer(Arc<Ring>);
pub(crate) struct Consumer(Arc<Ring>);

/// A queue holding at least `capacity` samples.
pub(crate) fn ring(capacity: usize) -> (Producer, Consumer) {
    // A power of two, so that the counters wrapping round does not disturb the positions.
    let size = capacity.max(2).next_power_of_two();
    let ring = Arc::new(Ring {
        slots: (0..size).map(|_| AtomicU32::new(0)).collect(),
        written: AtomicUsize::new(0),
        read: AtomicUsize::new(0),
    });
    (Producer(ring.clone()), Consumer(ring))
}

impl Producer {
    pub fn capacity(&self) -> usize {
        self.0.slots.len()
    }

    /// How many samples are waiting to be read.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Writes as many of `samples` as fit and says how many that was.
    pub fn push(&mut self, samples: &[f32]) -> usize {
        let ring = &*self.0;
        let size = ring.slots.len();
        let written = ring.written.load(Ordering::Relaxed);
        let free = size - written.wrapping_sub(ring.read.load(Ordering::Acquire));
        let n = samples.len().min(free);
        for (i, s) in samples[..n].iter().enumerate() {
            ring.slots[written.wrapping_add(i) & (size - 1)].store(s.to_bits(), Ordering::Relaxed);
        }
        ring.written
            .store(written.wrapping_add(n), Ordering::Release);
        n
    }
}

impl Consumer {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Reads up to `out.len()` samples into the front of `out` and says how many.
    pub fn pop(&mut self, out: &mut [f32]) -> usize {
        let ring = &*self.0;
        let size = ring.slots.len();
        let read = ring.read.load(Ordering::Relaxed);
        let n = out
            .len()
            .min(ring.written.load(Ordering::Acquire).wrapping_sub(read));
        for (i, o) in out[..n].iter_mut().enumerate() {
            *o = f32::from_bits(
                ring.slots[read.wrapping_add(i) & (size - 1)].load(Ordering::Relaxed),
            );
        }
        ring.read.store(read.wrapping_add(n), Ordering::Release);
        n
    }

    /// Throws away everything waiting.
    pub fn clear(&mut self) {
        let ring = &*self.0;
        ring.read
            .store(ring.written.load(Ordering::Acquire), Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_order_and_refuses_what_does_not_fit() {
        let (mut tx, mut rx) = ring(6);
        assert_eq!(tx.capacity(), 8);
        assert_eq!(tx.push(&[1.0, 2.0, 3.0, 4.0, 5.0]), 5);
        let mut out = [0.0; 3];
        assert_eq!(rx.pop(&mut out), 3);
        assert_eq!(out, [1.0, 2.0, 3.0]);
        // Wraps round the end, and only six fit beside the two still waiting.
        assert_eq!(tx.push(&[6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0]), 6);
        assert_eq!(tx.len(), 8);
        let mut out = [0.0; 16];
        assert_eq!(rx.pop(&mut out), 8);
        assert_eq!(out[..8], [4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0]);
        assert_eq!(rx.pop(&mut out), 0);
    }

    #[test]
    fn clear_drops_what_waits() {
        let (mut tx, mut rx) = ring(8);
        tx.push(&[1.0; 5]);
        rx.clear();
        assert_eq!(rx.len(), 0);
        tx.push(&[2.0; 8]);
        let mut out = [0.0; 8];
        assert_eq!(rx.pop(&mut out), 8);
        assert_eq!(out, [2.0; 8]);
    }

    #[test]
    fn two_threads_lose_nothing() {
        let (mut tx, mut rx) = ring(64);
        const TOTAL: usize = 200_000;
        let writer = std::thread::spawn(move || {
            let mut next = 0usize;
            while next < TOTAL {
                let chunk: Vec<f32> = (next..(next + 7).min(TOTAL)).map(|i| i as f32).collect();
                next += tx.push(&chunk);
            }
        });
        let mut expect = 0usize;
        let mut out = [0.0; 5];
        while expect < TOTAL {
            let n = rx.pop(&mut out);
            for s in &out[..n] {
                assert_eq!(*s, expect as f32);
                expect += 1;
            }
        }
        writer.join().unwrap();
    }
}
