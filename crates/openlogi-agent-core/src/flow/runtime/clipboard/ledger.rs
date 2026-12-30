//! What clipboard sync knows, and what it decides from it. No I/O.

use std::collections::HashMap;
use std::sync::Arc;

use openlogi_flow::clipboard::{TextDigest, TextOffer};
use openlogi_flow::sas::PublicKey;

/// A peer's announce in the order all of them arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) struct Ticket(u64);

/// The last text this machine announced.
struct Offered {
    /// The peer it was announced to. No other peer may fetch it.
    to: PublicKey,
    text: Arc<TextOffer>,
    /// The clipboard's change count when the text was read off it.
    change: u32,
}

#[derive(Default)]
pub(super) struct Ledger {
    /// The last generation this machine announced; the first is 1.
    sequence: u64,
    offered: Option<Offered>,
    /// This clipboard's change count at the last sync either way. Another count
    /// means that something was copied here since.
    synced_at: Option<u32>,
    /// The text each peer is known to have held at a sync.
    peer_holds: HashMap<PublicKey, TextDigest>,
    /// The newest generation each peer announced on its current connection.
    announced: HashMap<PublicKey, u64>,
    /// The newest announce of any peer.
    newest: Ticket,
}

impl Ledger {
    /// The generation to announce to `to` for `text`, read off this clipboard
    /// at `change`. `None` when the peer gains nothing from it.
    ///
    /// That is only when nothing was copied here since the last sync and the
    /// peer is known to have held the text. Sending it again would put it back
    /// over whatever the user copied there since, such as an image, which this
    /// sync cannot carry.
    pub(super) fn offer(
        &mut self,
        to: PublicKey,
        text: String,
        change: u32,
    ) -> Option<Arc<TextOffer>> {
        let text = Arc::new(TextOffer::new(self.sequence + 1, text).ok()?);
        if self.synced_at == Some(change) && self.peer_holds.get(&to) == Some(&text.digest()) {
            return None;
        }
        self.sequence = text.sequence();
        self.offered = Some(Offered {
            to,
            text: Arc::clone(&text),
            change,
        });
        Some(text)
    }

    /// The text `peer` may fetch.
    pub(super) fn offered_to(&self, peer: PublicKey) -> Option<Arc<TextOffer>> {
        self.offered
            .as_ref()
            .filter(|offered| offered.to == peer)
            .map(|offered| Arc::clone(&offered.text))
    }

    /// `peer` fetched all of generation `sequence`.
    pub(super) fn served(&mut self, peer: PublicKey, sequence: u64) {
        let synced = self
            .offered
            .as_ref()
            .filter(|offered| offered.to == peer && offered.text.sequence() == sequence)
            .map(|offered| (offered.text.digest(), offered.change));
        if let Some((digest, change)) = synced {
            self.synced(peer, digest, change);
        }
    }

    /// The text `peer` announced is on this clipboard, whose change count is
    /// `change` with it.
    pub(super) fn synced(&mut self, peer: PublicKey, digest: TextDigest, change: u32) {
        self.synced_at = Some(change);
        self.peer_holds.insert(peer, digest);
    }

    /// `peer` is on a new connection, on which it may count its generations
    /// from the start again.
    pub(super) fn connection_started(&mut self, peer: PublicKey) {
        self.announced.remove(&peer);
    }

    /// `peer` announced generation `sequence`. `None` when it announced a newer
    /// one before; announces are read in parallel, so they can swap places.
    pub(super) fn announced(&mut self, peer: PublicKey, sequence: u64) -> Option<Ticket> {
        let newest = self.announced.entry(peer).or_default();
        if sequence <= *newest {
            return None;
        }
        *newest = sequence;
        self.newest.0 += 1;
        Some(self.newest)
    }

    /// Whether no peer announced anything after `ticket`. Text of an older
    /// announce must not be written any more.
    pub(super) fn is_newest(&self, ticket: Ticket) -> bool {
        ticket == self.newest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: PublicKey = PublicKey::new([1; 32]);
    const TWO: PublicKey = PublicKey::new([2; 32]);

    fn offer(ledger: &mut Ledger, to: PublicKey, text: &str, change: u32) -> Option<u64> {
        ledger
            .offer(to, text.to_owned(), change)
            .map(|offer| offer.sequence())
    }

    #[test]
    fn only_the_peer_the_text_was_announced_to_may_fetch_it() {
        let mut ledger = Ledger::default();
        assert_eq!(offer(&mut ledger, ONE, "older", 1), Some(1));
        assert_eq!(offer(&mut ledger, ONE, "newer", 2), Some(2));

        assert_eq!(ledger.offered_to(ONE).unwrap().sequence(), 2);
        assert!(ledger.offered_to(TWO).is_none());
        // Nor does a fetch by another peer count as sharing it.
        ledger.served(TWO, 2);
        assert_eq!(offer(&mut ledger, TWO, "newer", 2), Some(3));
    }

    #[test]
    fn text_a_peer_held_is_offered_again_only_after_another_copy_here() {
        let mut ledger = Ledger::default();
        offer(&mut ledger, ONE, "copied", 4);
        ledger.served(ONE, 1);

        assert_eq!(offer(&mut ledger, ONE, "copied", 4), None);
        // A third computer has not seen it: the text goes on with the pointer.
        assert_eq!(offer(&mut ledger, TWO, "copied", 4), Some(2));
        // The user copied the same text again because they want it over there.
        assert_eq!(offer(&mut ledger, ONE, "copied", 5), Some(3));
    }

    #[test]
    fn text_taken_from_a_peer_is_not_sent_back() {
        let mut ledger = Ledger::default();
        ledger.synced(ONE, TextDigest::of("from the peer"), 7);

        assert_eq!(offer(&mut ledger, ONE, "from the peer", 7), None);
        assert_eq!(offer(&mut ledger, ONE, "copied here", 8), Some(1));
    }

    #[test]
    fn a_fetch_of_a_superseded_generation_shares_nothing() {
        let mut ledger = Ledger::default();
        offer(&mut ledger, ONE, "older", 1);
        offer(&mut ledger, ONE, "newer", 2);
        ledger.served(ONE, 1);

        assert_eq!(offer(&mut ledger, ONE, "older", 1), Some(3));
    }

    #[test]
    fn a_newer_announce_of_any_peer_supersedes_an_older_one() {
        let mut ledger = Ledger::default();
        let first = ledger.announced(ONE, 1).unwrap();
        assert!(ledger.is_newest(first));
        let second = ledger.announced(TWO, 1).unwrap();
        assert!(!ledger.is_newest(first));
        assert!(ledger.is_newest(second));
    }

    #[test]
    fn announces_that_swapped_places_keep_the_newest() {
        let mut ledger = Ledger::default();
        let newer = ledger.announced(ONE, 2).unwrap();
        assert_eq!(ledger.announced(ONE, 1), None);
        assert_eq!(ledger.announced(ONE, 2), None);
        assert!(ledger.is_newest(newer));

        // The peer restarted and counts from the start.
        ledger.connection_started(ONE);
        assert!(ledger.announced(ONE, 1).is_some());
    }
}
