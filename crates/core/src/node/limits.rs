//! Budgets. A validly signed event is never refused for being one too many (that would
//! stall its author's log), so what limits there are work by going slower: a `Bucket`
//! says how long to hold off, and the reader sleeps that long, which leaves the excess
//! waiting in the sender's buffers.

use super::*;

/// A budget that refills at a steady rate, up to a ceiling.
pub(super) struct Bucket {
    tokens: f64,
    cap: f64,
    rate: f64,
    last: Instant,
}

impl Bucket {
    pub(super) fn new(cap: f64, per_second: f64) -> Self {
        Self {
            tokens: cap,
            cap,
            rate: per_second,
            last: Instant::now(),
        }
    }

    fn refill(&mut self) {
        let now = Instant::now();
        let gained = now.duration_since(self.last).as_secs_f64() * self.rate;
        self.tokens = (self.tokens + gained).min(self.cap);
        self.last = now;
    }

    /// Takes `n` if there is that much.
    pub(super) fn try_take(&mut self, n: f64) -> bool {
        self.refill();
        if self.tokens < n {
            return false;
        }
        self.tokens -= n;
        true
    }

    /// Takes `n` whether it is there or not, and says how long to hold off for the budget
    /// to be back in credit.
    pub(super) fn take(&mut self, n: f64) -> Duration {
        self.refill();
        self.tokens -= n;
        if self.tokens >= 0.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64((-self.tokens / self.rate).min(3600.0))
        }
    }

    /// Changes the ceiling and the rate, keeping what has been used.
    pub(super) fn reshape(&mut self, cap: f64, per_second: f64) {
        self.refill();
        self.tokens = self.tokens.min(cap);
        self.cap = cap;
        self.rate = per_second;
    }
}

/// What one device may send us and ask of us in one room. It belongs to the device, not
/// to a connection: hanging up and dialling again does not refill it.
pub(super) struct Budget {
    /// Events and bytes of events taken in: a burst big enough for real catching up, then
    /// a steady rate.
    pub(super) events_in: Mutex<Bucket>,
    pub(super) bytes_in: Mutex<Bucket>,
    /// How often it may ask to be caught up, and change its voice state.
    pub(super) haves: Mutex<Bucket>,
    pub(super) voice_changes: Mutex<Bucket>,
    /// Voice frames (a little over the 50 a second speech makes) and passed-on voice notes.
    pub(super) voice_frames: Mutex<Bucket>,
    pub(super) presence: Mutex<Bucket>,
    /// Requests to watch our screen.
    pub(super) watches: Mutex<Bucket>,
    /// Bytes of images, and of events when catching it up, that it may have from us.
    pub(super) upload: Mutex<Bucket>,
    pub(super) sync_out: Mutex<Bucket>,
    used: Mutex<Instant>,
}

/// Budgets of devices not seen for this long are forgotten.
const BUDGET_IDLE: Duration = Duration::from_secs(3600);

impl Budget {
    fn new(policy: &Policy) -> Self {
        const MB: f64 = 1024.0 * 1024.0;
        Self {
            // The steady rate is what a room's whole history is caught up at once the
            // burst is spent: a hundred thousand events in under ten minutes.
            events_in: Mutex::new(Bucket::new(20_000.0, 200.0)),
            bytes_in: Mutex::new(Bucket::new(32.0 * MB, 128.0 * 1024.0)),
            haves: Mutex::new(Bucket::new(4.0, 0.2)),
            voice_changes: Mutex::new(Bucket::new(6.0, 1.0)),
            voice_frames: Mutex::new(Bucket::new(100.0, 75.0)),
            presence: Mutex::new(Bucket::new(64.0, 8.0)),
            watches: Mutex::new(Bucket::new(4.0, 0.5)),
            upload: Mutex::new(Bucket::new(
                policy.serve_burst as f64,
                policy.serve_rate as f64,
            )),
            sync_out: Mutex::new(Bucket::new(32.0 * MB, 256.0 * 1024.0)),
            used: Mutex::new(Instant::now()),
        }
    }
}

impl Room {
    /// The budget of one device in this room, made the first time it is wanted.
    pub(super) fn budget(&self, device: &DeviceId, policy: &Policy) -> Arc<Budget> {
        let mut budgets = lock(&self.budgets);
        if budgets.len() >= 256 {
            budgets.retain(|_, b| lock(&b.used).elapsed() < BUDGET_IDLE);
        }
        let budget = budgets
            .entry(*device)
            .or_insert_with(|| Arc::new(Budget::new(policy)))
            .clone();
        *lock(&budget.used) = Instant::now();
        budget
    }

    /// The settings changed: what peers may have from us follows them at once, for the
    /// connections that are open too.
    pub(super) fn reshape_budgets(&self, policy: &Policy) {
        for budget in lock(&self.budgets).values() {
            lock(&budget.upload).reshape(policy.serve_burst as f64, policy.serve_rate as f64);
        }
    }
}

/// Connections being accepted that have not got as far as saying who they are: in all,
/// and from one endpoint.
const MAX_HANDSHAKES: usize = 64;
const MAX_HANDSHAKES_EACH: usize = 4;

#[derive(Default)]
pub(super) struct Handshakes {
    total: usize,
    each: HashMap<DeviceId, usize>,
}

pub(super) struct HandshakeGuard {
    all: Arc<Mutex<Handshakes>>,
    peer: DeviceId,
}

impl Drop for HandshakeGuard {
    fn drop(&mut self) {
        let mut all = lock(&self.all);
        all.total = all.total.saturating_sub(1);
        if let Some(n) = all.each.get_mut(&self.peer) {
            *n -= 1;
            if *n == 0 {
                all.each.remove(&self.peer);
            }
        }
    }
}

impl Inner {
    /// Counts a connection that has yet to show who it is, or refuses it if there are too
    /// many of those. Dropping the result stops the count.
    pub(super) fn begin_handshake(&self, peer: DeviceId) -> Result<HandshakeGuard> {
        let mut all = lock(&self.handshakes);
        ensure!(
            all.total < MAX_HANDSHAKES,
            "too many connections starting at once"
        );
        let each = all.each.entry(peer).or_insert(0);
        ensure!(
            *each < MAX_HANDSHAKES_EACH,
            "too many connections from this endpoint"
        );
        *each += 1;
        all.total += 1;
        Ok(HandshakeGuard {
            all: self.handshakes.clone(),
            peer,
        })
    }
}

/// How long to wait between tries of something that keeps failing: 8, 16, 32, then 64
/// seconds. Used for dialling members and for dialling our own other devices.
#[derive(Default)]
pub(super) struct Backoff(HashMap<DeviceId, (u32, Instant)>);

impl Backoff {
    pub(super) fn ready(&self, target: &DeviceId, now: Instant) -> bool {
        self.0.get(target).is_none_or(|(_, at)| *at <= now)
    }

    pub(super) fn failed(&mut self, target: DeviceId) {
        let entry = self.0.entry(target).or_insert((0, Instant::now()));
        entry.0 = (entry.0 + 1).min(4);
        entry.1 = Instant::now() + Duration::from_secs(4 << entry.0);
    }

    pub(super) fn clear(&mut self, target: &DeviceId) {
        self.0.remove(target);
    }
}

/// Of two connections between the same pair, opened at the same moment from both ends,
/// which one both ends keep: the one dialled by the smaller ID. True if the new
/// connection is the one to drop.
pub(super) fn loses_tie(
    me: &DeviceId,
    peer: &DeviceId,
    new_we_dialed: bool,
    old_we_dialed: bool,
) -> bool {
    let dialer = |we: bool| if we { me } else { peer };
    dialer(new_we_dialed) > dialer(old_we_dialed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bucket_is_spent_and_reshaped() {
        let mut bucket = Bucket::new(2.0, 1.0);
        assert!(bucket.try_take(2.0));
        assert!(!bucket.try_take(1.0));
        // Overdrawn by two at one a second: about two seconds to wait.
        let wait = bucket.take(2.0);
        assert!(wait > Duration::from_millis(1500) && wait <= Duration::from_secs(2));
        let mut bucket = Bucket::new(10.0, 1.0);
        bucket.reshape(3.0, 1.0);
        assert!(bucket.try_take(3.0) && !bucket.try_take(1.0));
    }

    #[test]
    fn both_ends_keep_the_same_connection() {
        let (a, b) = (
            DeviceId::from_key(iroh::SecretKey::generate().public()),
            DeviceId::from_key(iroh::SecretKey::generate().public()),
        );
        // A holds the one it dialled and sees B's arrive; B the reverse.
        let a_drops_new = loses_tie(&a, &b, false, true);
        let b_drops_new = loses_tie(&b, &a, false, true);
        assert_ne!(a_drops_new, b_drops_new);
        // The survivor is the one dialled by the smaller ID.
        assert_eq!(a_drops_new, b > a);
    }

    #[test]
    fn failing_dials_are_spaced_out() {
        let target = DeviceId::from_key(iroh::SecretKey::generate().public());
        let mut backoff = Backoff::default();
        assert!(backoff.ready(&target, Instant::now()));
        backoff.failed(target);
        assert!(!backoff.ready(&target, Instant::now()));
        assert!(backoff.ready(&target, Instant::now() + Duration::from_secs(9)));
        backoff.clear(&target);
        assert!(backoff.ready(&target, Instant::now()));
    }
}
