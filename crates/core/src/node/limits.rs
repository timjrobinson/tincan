//! Counting connections that have not said who they are yet.

use super::*;

impl Inner {
    /// Counts a connection that has yet to show who it is, or refuses it if there are too
    /// many of those. Dropping the result stops the count.
    pub(super) fn begin_handshake(&self, peer: PublicKey) -> Result<HandshakeGuard> {
        let mut all = lock(&self.handshakes);
        ensure!(all.total < MAX_HANDSHAKES, "too many connections starting at once");
        let each = all.each.entry(peer).or_insert(0);
        ensure!(*each < MAX_HANDSHAKES_EACH, "too many connections from this endpoint");
        *each += 1;
        all.total += 1;
        Ok(HandshakeGuard {
            all: self.handshakes.clone(),
            peer,
        })
    }
}
