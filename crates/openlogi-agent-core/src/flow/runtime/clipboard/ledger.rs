//! What clipboard sync knows, and what it decides from it. No I/O.

use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::Arc;

use openlogi_flow::clipboard::ContentDigest;
use openlogi_flow::sas::PublicKey;

use super::offer::{Contents, Offer};

/// A peer's announce: its place in the order all of them arrived, and this
/// clipboard's change count at that moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Ticket {
    order: u64,
    change: u32,
}

/// One copy on this clipboard. The same contents copied again are another one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Copied {
    digest: ContentDigest,
    change: u32,
}

struct Offered {
    /// No other peer may fetch it.
    to: PublicKey,
    offer: Arc<Offer>,
    copied: Copied,
}

#[derive(Default)]
pub(super) struct Ledger {
    /// The last generation this machine announced; the first is 1.
    sequence: u64,
    offered: Option<Offered>,
    /// What this clipboard held when each peer was last done with it. Most often
    /// both had the same contents then.
    shared: HashMap<PublicKey, Copied>,
    /// The generation of each peer's files that this machine is done with.
    settled: HashMap<PublicKey, u64>,
    /// The newest generation each peer announced on its current connection.
    announced: HashMap<PublicKey, u64>,
    /// The order of the newest announce of any peer.
    newest: u64,
    /// The change counts that what a peer sent last went through as it was put on
    /// this clipboard.
    received: Option<RangeInclusive<u32>>,
}

impl Ledger {
    /// The generation to announce to `to` for `contents`, read off this clipboard
    /// at `change`. `None` when the peer had this very copy already. Sending it
    /// again would put it back over whatever the user copied there since, such
    /// as an image, which this sync cannot carry.
    pub(super) fn offer(
        &mut self,
        to: PublicKey,
        contents: Contents,
        change: u32,
    ) -> Option<Arc<Offer>> {
        let offer = Arc::new(Offer::new(self.sequence + 1, contents)?);
        let copied = Copied {
            digest: offer.digest(),
            change,
        };
        if self.shared.get(&to) == Some(&copied) {
            return None;
        }
        self.sequence = offer.sequence();
        self.offered = Some(Offered {
            to,
            offer: Arc::clone(&offer),
            copied,
        });
        Some(offer)
    }

    pub(super) fn offered_to(&self, peer: PublicKey) -> Option<Arc<Offer>> {
        self.offered
            .as_ref()
            .filter(|offered| offered.to == peer)
            .map(|offered| Arc::clone(&offered.offer))
    }

    /// `peer` is done with generation `sequence`: it received the text, or it
    /// reported the files as settled.
    pub(super) fn settled_by(&mut self, peer: PublicKey, sequence: u64) {
        if let Some(offered) = &self.offered
            && offered.to == peer
            && offered.offer.sequence() == sequence
        {
            self.shared.insert(peer, offered.copied);
        }
    }

    /// This machine is done with the files of `peer`'s generation `sequence`.
    pub(super) fn settle(&mut self, peer: PublicKey, sequence: u64) {
        self.settled.insert(peer, sequence);
    }

    /// The generation to report to `peer` as settled. It ends with the next
    /// announce: the peer no longer asks about the one before.
    pub(super) fn to_report(&self, peer: PublicKey) -> Option<u64> {
        self.settled.get(&peer).copied()
    }

    /// What `peer` announced is on this clipboard. Its change count went from the
    /// start of `changes` to the end on the way.
    pub(super) fn received(
        &mut self,
        peer: PublicKey,
        digest: ContentDigest,
        changes: RangeInclusive<u32>,
    ) {
        let change = *changes.end();
        self.shared.insert(peer, Copied { digest, change });
        self.received = Some(changes);
    }

    /// `peer` is on a new connection, on which it may count its generations
    /// from the start again.
    pub(super) fn connection_started(&mut self, peer: PublicKey) {
        self.announced.remove(&peer);
    }

    /// `peer` announced generation `sequence` while this clipboard's change
    /// count was `change`. `None` when it announced a newer one before;
    /// announces are read in parallel, so they can swap places.
    pub(super) fn announced(
        &mut self,
        peer: PublicKey,
        sequence: u64,
        change: u32,
    ) -> Option<Ticket> {
        let newest = self.announced.entry(peer).or_default();
        if sequence <= *newest {
            return None;
        }
        *newest = sequence;
        self.newest += 1;
        self.settled.remove(&peer);
        Some(Ticket {
            order: self.newest,
            change,
        })
    }

    /// The change count this clipboard still has unless something was copied
    /// here after the announce of `ticket` arrived. `None` when a peer announced
    /// something after it, which makes its contents too old to write.
    pub(super) fn unchanged_since(&self, ticket: Ticket) -> Option<u32> {
        if ticket.order != self.newest {
            return None;
        }
        // What the announce before this one brought can land after this one
        // arrived. That is not a copy by the user.
        Some(match &self.received {
            Some(changes) if changes.contains(&ticket.change) => *changes.end(),
            _ => ticket.change,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: PublicKey = PublicKey::new([1; 32]);
    const TWO: PublicKey = PublicKey::new([2; 32]);

    fn offer(ledger: &mut Ledger, to: PublicKey, text: &str, change: u32) -> Option<u64> {
        ledger
            .offer(to, Contents::Text(text.to_owned()), change)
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
        ledger.settled_by(TWO, 2);
        assert_eq!(offer(&mut ledger, TWO, "newer", 2), Some(3));
    }

    #[test]
    fn text_a_peer_had_is_offered_again_only_after_another_copy_here() {
        let mut ledger = Ledger::default();
        offer(&mut ledger, ONE, "copied", 4);
        ledger.settled_by(ONE, 1);

        assert_eq!(offer(&mut ledger, ONE, "copied", 4), None);
        // The user copied the same text again because they want it over there.
        assert_eq!(offer(&mut ledger, ONE, "copied", 5), Some(2));
    }

    #[test]
    fn what_one_peer_got_says_nothing_about_another() {
        let mut ledger = Ledger::default();
        offer(&mut ledger, ONE, "copied", 4);
        ledger.settled_by(ONE, 1);

        // Copied again, and taken to the second peer first.
        assert_eq!(offer(&mut ledger, TWO, "copied", 5), Some(2));
        ledger.settled_by(TWO, 2);
        assert_eq!(offer(&mut ledger, ONE, "copied", 5), Some(3));
        assert_eq!(offer(&mut ledger, TWO, "copied", 5), None);
    }

    #[test]
    fn text_taken_from_a_peer_is_not_sent_back() {
        let mut ledger = Ledger::default();
        ledger.received(ONE, ContentDigest::of("from the peer"), 5..=7);

        assert_eq!(offer(&mut ledger, ONE, "from the peer", 7), None);
        assert_eq!(offer(&mut ledger, ONE, "copied here", 8), Some(1));
    }

    #[test]
    fn a_fetch_of_a_superseded_generation_shares_nothing() {
        let mut ledger = Ledger::default();
        offer(&mut ledger, ONE, "older", 1);
        offer(&mut ledger, ONE, "newer", 2);
        ledger.settled_by(ONE, 1);

        assert_eq!(offer(&mut ledger, ONE, "older", 1), Some(3));
    }

    #[test]
    fn a_newer_announce_of_any_peer_supersedes_an_older_one() {
        let mut ledger = Ledger::default();
        let first = ledger.announced(ONE, 1, 3).unwrap();
        assert_eq!(ledger.unchanged_since(first), Some(3));
        let second = ledger.announced(TWO, 1, 4).unwrap();
        assert_eq!(ledger.unchanged_since(first), None);
        assert_eq!(ledger.unchanged_since(second), Some(4));
    }

    #[test]
    fn announces_that_swapped_places_keep_the_newest() {
        let mut ledger = Ledger::default();
        let newer = ledger.announced(ONE, 2, 3).unwrap();
        assert_eq!(ledger.announced(ONE, 1, 3), None);
        assert_eq!(ledger.announced(ONE, 2, 3), None);
        assert_eq!(ledger.unchanged_since(newer), Some(3));

        // The peer restarted and counts from the start.
        ledger.connection_started(ONE);
        assert!(ledger.announced(ONE, 1, 3).is_some());
    }

    /// The peer can start again and count from 1, so a report about the files
    /// before could name the new ones.
    #[test]
    fn files_are_reported_until_the_peer_announces_something_newer() {
        let mut ledger = Ledger::default();
        ledger.announced(ONE, 1, 3).unwrap();
        ledger.settle(ONE, 1);
        assert_eq!(ledger.to_report(ONE), Some(1));
        assert_eq!(ledger.to_report(TWO), None);

        ledger.connection_started(ONE);
        ledger.announced(TWO, 1, 3).unwrap();
        assert_eq!(ledger.to_report(ONE), Some(1));
        ledger.announced(ONE, 1, 3).unwrap();
        assert_eq!(ledger.to_report(ONE), None);
    }

    /// An announce can arrive before, while, or after the text of the one before
    /// it is written.
    #[test]
    fn text_written_for_the_announce_before_is_no_copy_by_the_user() {
        for (arrived_at, expected) in [(4, 4), (5, 7), (6, 7), (7, 7), (8, 8)] {
            let mut ledger = Ledger::default();
            let next = ledger.announced(ONE, 2, arrived_at).unwrap();
            ledger.received(ONE, ContentDigest::of("the text before"), 5..=7);
            assert_eq!(ledger.unchanged_since(next), Some(expected));
        }
    }
}
