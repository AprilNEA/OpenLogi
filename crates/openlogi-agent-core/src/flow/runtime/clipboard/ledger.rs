//! What clipboard sync knows, and what it decides from it. No I/O.

use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::Arc;

use openlogi_flow::clipboard::{TextDigest, TextOffer};
use openlogi_flow::sas::PublicKey;

/// A peer's announce: its place in the order all of them arrived, and this
/// clipboard's change count at that moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Ticket {
    order: u64,
    change: u32,
}

/// One text on this clipboard. The same text copied again is another one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Copied {
    digest: TextDigest,
    change: u32,
}

/// The last text this machine announced.
struct Offered {
    /// The peer it was announced to. No other peer may fetch it.
    to: PublicKey,
    text: Arc<TextOffer>,
    copied: Copied,
}

#[derive(Default)]
pub(super) struct Ledger {
    /// The last generation this machine announced; the first is 1.
    sequence: u64,
    offered: Option<Offered>,
    /// What this clipboard held when it last had the same text as each peer's.
    shared: HashMap<PublicKey, Copied>,
    /// The newest generation each peer announced on its current connection.
    announced: HashMap<PublicKey, u64>,
    /// The order of the newest announce of any peer.
    newest: u64,
    /// The change counts the last text received from a peer went through as it
    /// was put on this clipboard.
    received: Option<RangeInclusive<u32>>,
}

impl Ledger {
    /// The generation to announce to `to` for `text`, read off this clipboard
    /// at `change`. `None` when the peer had this very copy already. Sending it
    /// again would put it back over whatever the user copied there since, such
    /// as an image, which this sync cannot carry.
    pub(super) fn offer(
        &mut self,
        to: PublicKey,
        text: String,
        change: u32,
    ) -> Option<Arc<TextOffer>> {
        let text = Arc::new(TextOffer::new(self.sequence + 1, text).ok()?);
        let copied = Copied {
            digest: text.digest(),
            change,
        };
        if self.shared.get(&to) == Some(&copied) {
            return None;
        }
        self.sequence = text.sequence();
        self.offered = Some(Offered {
            to,
            text: Arc::clone(&text),
            copied,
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
        if let Some(offered) = &self.offered
            && offered.to == peer
            && offered.text.sequence() == sequence
        {
            self.shared.insert(peer, offered.copied);
        }
    }

    /// The text `peer` announced is on this clipboard. Its change count went
    /// from the start of `changes` to the end on the way.
    pub(super) fn received(
        &mut self,
        peer: PublicKey,
        digest: TextDigest,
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
        Some(Ticket {
            order: self.newest,
            change,
        })
    }

    /// The change count this clipboard still has unless something was copied
    /// here after the announce of `ticket` arrived. `None` when a peer announced
    /// something after it, which makes its text too old to write.
    pub(super) fn unchanged_since(&self, ticket: Ticket) -> Option<u32> {
        if ticket.order != self.newest {
            return None;
        }
        // The text of the announce before this one can land after this one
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
    fn text_a_peer_had_is_offered_again_only_after_another_copy_here() {
        let mut ledger = Ledger::default();
        offer(&mut ledger, ONE, "copied", 4);
        ledger.served(ONE, 1);

        assert_eq!(offer(&mut ledger, ONE, "copied", 4), None);
        // The user copied the same text again because they want it over there.
        assert_eq!(offer(&mut ledger, ONE, "copied", 5), Some(2));
    }

    #[test]
    fn what_one_peer_got_says_nothing_about_another() {
        let mut ledger = Ledger::default();
        offer(&mut ledger, ONE, "copied", 4);
        ledger.served(ONE, 1);

        // Copied again, and taken to the second peer first.
        assert_eq!(offer(&mut ledger, TWO, "copied", 5), Some(2));
        ledger.served(TWO, 2);
        assert_eq!(offer(&mut ledger, ONE, "copied", 5), Some(3));
        assert_eq!(offer(&mut ledger, TWO, "copied", 5), None);
    }

    #[test]
    fn text_taken_from_a_peer_is_not_sent_back() {
        let mut ledger = Ledger::default();
        ledger.received(ONE, TextDigest::of("from the peer"), 5..=7);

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

    /// An announce can arrive before, while, or after the text of the one before
    /// it is written.
    #[test]
    fn text_written_for_the_announce_before_is_no_copy_by_the_user() {
        for (arrived_at, expected) in [(4, 4), (5, 7), (6, 7), (7, 7), (8, 8)] {
            let mut ledger = Ledger::default();
            let next = ledger.announced(ONE, 2, arrived_at).unwrap();
            ledger.received(ONE, TextDigest::of("the text before"), 5..=7);
            assert_eq!(ledger.unchanged_since(next), Some(expected));
        }
    }
}
