//! When the next picture is due, whether the stream is falling behind, and when a key
//! frame may be made. Nothing here reads a clock or waits: the stream's thread says what
//! time it is, which is what lets all of it be tried.

use std::time::{Duration, Instant};

/// A key frame is not made more often than this, however many ask.
pub(crate) const KEY_GAP: Duration = Duration::from_millis(1500);
/// Late this many pictures more than on time, with the encoder to blame, the stream is
/// behind for good.
const LATE_ENOUGH: u32 = 20;

/// Keeps the pictures evenly spaced, and counts the late ones.
pub(crate) struct Pacer {
    every: Duration,
    due: Instant,
    late: u32,
}

impl Pacer {
    pub fn new(every: Duration, now: Instant) -> Self {
        Self {
            every,
            due: now,
            late: 0,
        }
    }

    /// Starts over from `now`: after a pause, or with a new encoder, what was late
    /// before says nothing about what comes.
    pub fn restart(&mut self, now: Instant) {
        self.due = now;
        self.late = 0;
    }

    /// A new encoder has not been late yet.
    pub fn forgive(&mut self) {
        self.late = 0;
    }

    /// Called when a picture is done, at `now`, having spent `encoding` of its time
    /// waiting for the encoder. Gives when the next is due, or nothing if that is
    /// already past. A little lateness is made up for by starting the next at once;
    /// more than a picture's worth is not: those pictures are lost.
    ///
    /// A picture only counts as late when the encoder took a good part of it: reading a
    /// large screen can be slow too, and a screen that is waited for is not the
    /// encoder's doing. Collecting results a picture late (`behind`) helps with the one
    /// and does nothing for the other.
    pub fn done(&mut self, now: Instant, encoding: Duration) -> Option<Instant> {
        self.due += self.every;
        if self.due > now {
            if self.late < LATE_ENOUGH {
                self.late = self.late.saturating_sub(1);
            }
            return Some(self.due);
        }
        if encoding >= self.every / 4 {
            self.late = (self.late + 1).min(LATE_ENOUGH);
        }
        if now.duration_since(self.due) > self.every {
            self.due = now;
        }
        None
    }

    /// Whether the stream keeps falling behind while waiting for the encoder. Once it
    /// has, it stays so until `restart` or `forgive`.
    pub fn behind(&self) -> bool {
        self.late >= LATE_ENOUGH
    }
}

/// Decides which pictures are asked to be key frames: the first, the first after any
/// pause or change of encoder, and one whenever a viewer needs it, but never two within
/// `KEY_GAP` however many ask.
pub(crate) struct Keys {
    /// The count last given to `asked`.
    count: u64,
    wanted: bool,
    last: Option<Instant>,
}

impl Keys {
    pub fn new(count: u64) -> Self {
        Self {
            count,
            wanted: true,
            last: None,
        }
    }

    /// The count of requests as it stands: a change means someone asked.
    pub fn asked(&mut self, count: u64) {
        if count != self.count {
            self.count = count;
            self.wanted = true;
        }
    }

    /// The next picture has nothing before it to be decoded from.
    pub fn want(&mut self) {
        self.wanted = true;
    }

    /// Whether the picture about to be encoded, at `now`, should be asked to be a key
    /// frame. Counted from the asking: the key frame itself may come out a call later.
    pub fn take(&mut self, now: Instant) -> bool {
        let key = self.wanted
            && self
                .last
                .is_none_or(|last| now.duration_since(last) >= KEY_GAP);
        if key {
            self.last = Some(now);
        }
        key
    }

    /// A key frame came out of the encoder.
    pub fn made(&mut self) {
        self.wanted = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY: Duration = Duration::from_millis(10);
    const QUICK: Duration = Duration::from_millis(1);
    const SLOW: Duration = Duration::from_millis(9);

    #[test]
    fn pictures_on_time_are_evenly_spaced() {
        let start = Instant::now();
        let mut pacer = Pacer::new(EVERY, start);
        for n in 1..=50u32 {
            // Each takes 3 ms from when it was due.
            let now = start + EVERY * (n - 1) + Duration::from_millis(3);
            assert_eq!(pacer.done(now, QUICK), Some(start + EVERY * n));
        }
        assert!(!pacer.behind());
    }

    #[test]
    fn a_little_lateness_is_made_up_and_a_lot_is_dropped() {
        let start = Instant::now();
        let mut pacer = Pacer::new(EVERY, start);
        // 12 ms over one picture: the next is already due, by 2 ms.
        assert_eq!(pacer.done(start + Duration::from_millis(12), QUICK), None);
        // Done quickly, it is back on the original beat.
        assert_eq!(
            pacer.done(start + Duration::from_millis(14), QUICK),
            Some(start + EVERY * 2)
        );
        // 50 ms over the next: the beat starts over from there.
        let now = start + Duration::from_millis(70);
        assert_eq!(pacer.done(now, QUICK), None);
        assert_eq!(
            pacer.done(now + Duration::from_millis(2), QUICK),
            Some(now + EVERY)
        );
    }

    #[test]
    fn only_a_slow_encoder_puts_the_stream_behind() {
        let start = Instant::now();
        // Every picture late, and none of it the encoder's doing: a screen that is slow
        // to read, or to arrive.
        let mut pacer = Pacer::new(EVERY, start);
        let mut now = start;
        for _ in 0..100 {
            now += Duration::from_millis(50);
            assert_eq!(pacer.done(now, QUICK), None);
        }
        assert!(!pacer.behind());
        // Every picture a little late, most of it spent waiting for the encoder.
        let mut pacer = Pacer::new(EVERY, start);
        let mut now = start;
        for n in 0..LATE_ENOUGH {
            assert!(!pacer.behind(), "after {n}");
            now += Duration::from_millis(11);
            pacer.done(now, SLOW);
        }
        assert!(pacer.behind());
        // Being on time again does not undo it: collecting late is why it is on time.
        for _ in 0..100 {
            now += Duration::from_millis(5);
            pacer.done(now, QUICK);
        }
        assert!(pacer.behind());
        pacer.forgive();
        assert!(!pacer.behind());
    }

    #[test]
    fn late_now_and_then_is_not_behind() {
        let start = Instant::now();
        let mut pacer = Pacer::new(EVERY, start);
        let mut now = start;
        // One picture in three takes longer than its share, and the two after it make
        // up for it.
        for round in 0..200 {
            let late = round % 3 == 0;
            now += if late {
                Duration::from_millis(11)
            } else {
                Duration::from_millis(9)
            };
            pacer.done(now, SLOW);
        }
        assert!(!pacer.behind());
    }

    #[test]
    fn a_pause_starts_the_beat_over() {
        let start = Instant::now();
        let mut pacer = Pacer::new(EVERY, start);
        let later = start + Duration::from_secs(5);
        pacer.restart(later);
        assert_eq!(
            pacer.done(later + Duration::from_millis(2), QUICK),
            Some(later + EVERY)
        );
    }

    #[test]
    fn key_frames_come_when_needed_and_no_more_often_than_the_gap() {
        let start = Instant::now();
        let mut keys = Keys::new(3);
        // The first picture.
        assert!(keys.take(start));
        keys.made();
        assert!(!keys.take(start + Duration::from_millis(16)));
        // The same count again is not a request.
        keys.asked(3);
        assert!(!keys.take(start + Duration::from_millis(32)));
        // Someone asks, too soon after the last: it waits for the gap, then comes once.
        keys.asked(4);
        assert!(!keys.take(start + Duration::from_millis(500)));
        keys.asked(5);
        keys.asked(6);
        assert!(!keys.take(start + KEY_GAP - Duration::from_millis(1)));
        assert!(keys.take(start + KEY_GAP));
        // Asked for, but not out of the encoder yet (it gives results a call late): not
        // asked for twice.
        assert!(!keys.take(start + KEY_GAP + Duration::from_millis(16)));
        keys.made();
        assert!(!keys.take(start + KEY_GAP * 3));
        // A new encoder starts with one, gap or no gap since the asking being long past.
        keys.want();
        assert!(keys.take(start + KEY_GAP * 3));
    }
}
