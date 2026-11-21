//! OTP-size accounting for a process heap.
//!
//! Some of DREAM's heap objects are smaller than OTP's, which programs can observe
//! through heap sizes. A flatmap or heap binary has no size word, an off-heap binary
//! reference is two words where OTP has eight (an `ErlSubBits` over a `BinRef`), a
//! reference or magic reference is two words where OTP has three, and an external
//! pid, port or reference is two to four words where OTP has four to six. OTP's heap sizes
//! are visible to programs: `process_info` and `garbage_collection_info` report them,
//! `max_heap_size` limits them, and they decide whether a minor collection promotes
//! or falls back to a full sweep, and how large the next heap block is.
//!
//! [`OtpExtent`] keeps, beside the physical words, how many more words OTP's layout
//! takes in each region. Every OTP-visible size reads the region through the
//! [`RegionOwner`] methods below, so no padding words are ever written to the heap.
//!
//! Each surplus belongs to the region holding the objects. A collection clears the
//! surplus of every region it empties and measures again what it copies, one object
//! at a time ([`otp_extra_words`]). So an object moving from a fragment to the young
//! heap, or from the young heap to the old one, is counted once, in the region it
//! moves to. A literal copy's surplus on the old heap stays until the full sweep that
//! drops it. Data a minor collection promotes adds its own surplus alongside it.
//!
//! The young survivors' surplus is OTP's mature size (`high_water - heap_start`)
//! beyond `young_mature_limit`. That region holds only what the last collection kept
//! from outside an off-heap queue's unread messages, which OTP keeps off its heap.
//!
//! Each stored count saturates at `u32::MAX` words (32 GiB). That keeps the actor
//! record within its size budget.

use std::collections::HashMap;

use dreamvm_core_word::RawWord;

use crate::region::RegionOwner;
use crate::term_size::{TermWords, otp_extra_words, otp_terms_words};

/// The words OTP's layout of a process heap takes beyond DREAM's, by region.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OtpExtent {
    /// Beyond `fragment_words`, for the heap fragments made since the last collection.
    fragment: u32,
    /// Beyond `old_top`, for the old heap until the next full sweep.
    old: u32,
    /// Beyond the heap block's words above `young_mature_limit`, for the message
    /// copies placed on the block since the last collection.
    young: u32,
    /// Beyond `young_mature_limit`, for the survivors the last collection kept young.
    mature: u32,
}

fn saturate(words: usize) -> u32 {
    u32::try_from(words).unwrap_or(u32::MAX)
}

impl OtpExtent {
    /// Returns the young generation's surpluses, fragments' and heap block's, to
    /// those of `mark`, kept with a [`crate::region::YoungMark`].
    pub(crate) fn rewind_young(&mut self, mark: Self) {
        self.fragment = mark.fragment;
        self.young = mark.young;
    }

    /// Records the surplus of an object a minor collection promoted to the old heap.
    pub(crate) fn promote(&mut self, header: u64) {
        self.old = self.old.saturating_add(otp_extra_words(header));
    }

    /// Ends a collection, which absorbed every fragment and kept survivors whose OTP
    /// layout takes `mature` more words. A full sweep also empties the old heap.
    pub(crate) fn collected(&mut self, full: bool, mature: usize) {
        self.fragment = 0;
        self.young = 0;
        self.mature = saturate(mature);
        if full {
            self.old = 0;
        }
    }

    /// Sets the old heap's surplus to OTP's `otp_words` for a literal copy made into
    /// an empty old heap now holding `old_top` words.
    pub(crate) fn literal_copies(&mut self, otp_words: usize, old_top: usize) {
        self.old = saturate(otp_words.saturating_sub(old_top));
    }
}

/// The heap fragments' OTP words that an off-heap queue's unread messages hold. OTP
/// keeps such a message's fragments with the message, outside `MBUF_SIZE`, until a
/// receive moves exactly that message's fragments to the process
/// (`erts_save_message_in_proc`, erl_message.c). A collection absorbs every fragment,
/// so it [clears](Self::clear) them all. Boxed, as only an off-heap queue uses it.
#[derive(Debug, Default)]
pub struct QueuedFragments(Option<Box<QueuedShares>>);

#[derive(Debug, Default)]
struct QueuedShares {
    /// The sum of `by_root`.
    total: usize,
    /// Each unread message's share, by its root word. Every message with a share is
    /// a copy of its own, so no two share a root.
    by_root: HashMap<u64, usize>,
}

impl QueuedFragments {
    #[inline(always)]
    fn total(&self) -> usize {
        self.0.as_ref().map_or(0, |shares| shares.total)
    }

    pub(crate) fn clear(&mut self) {
        if let Some(shares) = self.0.as_deref_mut() {
            shares.total = 0;
            shares.by_root.clear();
        }
    }
}

impl RegionOwner {
    /// The words OTP's copy of `root` takes, as a send sizes a message
    /// (`size_object_litopt`): shared subterms are counted each time they appear,
    /// and literals not at all. To ask whether OTP's copy fits the heap, compare this
    /// with the free room the placement saw.
    pub fn otp_copy_words(&mut self, root: RawWord) -> usize {
        self.with_heap_mut(|heap| otp_terms_words(heap, &[root], TermWords::Copied, usize::MAX))
            .map_or(0, |(words, _)| words)
    }

    /// Charges `surplus` more words to the heap fragments, the part of OTP's copy
    /// beyond the words DREAM's fragment holds (`otp_copy_words` less its
    /// words). The next collection clears the charge when it absorbs the fragment.
    pub fn charge_fragment_surplus(&mut self, surplus: usize) {
        self.otp.fragment = self.otp.fragment.saturating_add(saturate(surplus));
    }

    /// Charges `surplus` more words to the heap block, the part of OTP's copy of a
    /// message placed there beyond the words DREAM's copy took (`otp_copy_words` less
    /// its words). The next collection clears the charge and measures the survivors
    /// again.
    pub fn charge_heap_surplus(&mut self, surplus: usize) {
        self.otp.young = self.otp.young.saturating_add(saturate(surplus));
    }

    /// Records that `otp_words` of the heap fragments, as OTP counts them, belong to
    /// `message`, an unread message of an off-heap queue: its delivered copy, or the
    /// literal copies a released literal area made for it (`handle_cla`,
    /// erl_proc_sig_queue.c), which may have replaced its root `was`. They count toward
    /// the process's memory, but not its `MBUF_SIZE` until received.
    pub fn queue_message_words(&mut self, was: RawWord, message: RawWord, otp_words: usize) {
        if otp_words == 0 {
            return;
        }
        let shares = self.queued.0.get_or_insert_default();
        let share = shares.by_root.remove(&was.0).unwrap_or(0) + otp_words;
        let replaced = shares.by_root.insert(message.0, share);
        debug_assert!(replaced.is_none(), "two queued messages at one root");
        shares.total += otp_words;
    }

    /// Moves the received message `root` of an off-heap queue into the process's heap
    /// fragments (`erts_save_message_in_proc`, erl_message.c): its fragments, as OTP
    /// counts them, now count toward `MBUF_SIZE`. A collection since its delivery has
    /// already absorbed what it held then.
    pub fn receive_queued(&mut self, root: RawWord) {
        if let Some(shares) = self.queued.0.as_deref_mut()
            && let Some(share) = shares.by_root.remove(&root.0)
        {
            shares.total -= share;
        }
    }

    /// The heap fragments' words as OTP counts them (`MBUF_SIZE`), less those an
    /// off-heap queue's unread messages hold: what `garbage_collection_info` reports as
    /// `mbuf_size`, and what a process compares with its free heap room to decide
    /// whether to collect.
    #[inline(always)]
    pub fn fragment_otp_words(&self) -> usize {
        (self.fragment_words + self.otp.fragment as usize).saturating_sub(self.queued.total())
    }

    /// The fragments' OTP words an off-heap queue's unread messages hold, which
    /// `process_info(_, memory)` counts with the message queue (`erts_process_memory`).
    #[inline(always)]
    pub fn queued_otp_words(&self) -> usize {
        self.queued.total()
    }

    /// The young generation's used words, heap block and fragments, as OTP counts
    /// them (`young_gen_usage`, erl_gc.c): the young usage a collection sizes its next
    /// heap block and a first old heap from.
    #[inline(always)]
    pub fn young_otp_words(&self) -> usize {
        self.young_top
            + self.otp.fragment as usize
            + self.otp.young as usize
            + self.otp.mature as usize
    }

    /// The old heap's used words as OTP counts them (`OLD_HTOP - OLD_HEAP`). This is
    /// the `old_heap_size` that `garbage_collection_info` reports, and what limits the
    /// room a minor collection can promote into.
    #[inline(always)]
    pub fn old_heap_words(&self) -> usize {
        self.old_top + self.otp.old as usize
    }

    /// OTP's mature size (`high_water - heap_start`): the `recent_size` that
    /// `garbage_collection_info` reports.
    #[inline(always)]
    #[must_use]
    pub fn mature_otp_words(&self) -> usize {
        self.young_mature_limit + self.otp.mature as usize
    }

    /// The heap block's used words as OTP counts them (`HTOP - HEAP_START`), with the
    /// surplus of its survivors and of the message copies placed since: the
    /// `heap_size` that `garbage_collection_info` reports.
    #[inline(always)]
    #[must_use]
    pub fn heap_top_otp_words(&self) -> usize {
        self.heap_top_words() + self.otp.mature as usize + self.otp.young as usize
    }

    /// Whether OTP's mature data fits in `room` old-heap words, which a minor
    /// collection needs to promote it (`minor_collection`, erl_gc.c).
    #[inline(always)]
    #[must_use]
    pub fn mature_fits_otp(&self, room: usize) -> bool {
        self.mature_otp_words() <= room
    }

    /// The heap block, fragments and old heap block as OTP counts them: the process's
    /// `total_heap_size` (`process_info_aux`, erl_bif_info.c).
    #[inline(always)]
    pub fn total_heap_otp_words(&self) -> usize {
        self.heap_block_words() + self.fragment_otp_words() + self.old.len()
    }
}

#[cfg(test)]
mod tests {
    use dreamvm_core_word::{SPACE_OLD, SPACE_YOUNG, TAG_BOXED, TAG_TUPLE};

    use super::*;

    #[test]
    fn surpluses_follow_objects_between_regions_once() {
        let mut heap = RegionOwner::with_capacity(64, 0);
        heap.young[..3].copy_from_slice(&[
            RawWord::tuple_header(2),
            RawWord::atom(1),
            RawWord::atom(2),
        ]);
        let keys = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, 0);
        let at = 3;
        heap.young[at..at + 4].copy_from_slice(&[
            RawWord::flatmap_header(2, 0),
            keys,
            RawWord::small(1),
            RawWord::small(2),
        ]);
        heap.young_top = at + 4;
        let mut roots = [RawWord::direct(TAG_BOXED, SPACE_YOUNG, at)];
        heap.collect_full(&mut roots, None, false);

        // A three-word keys tuple and a four-word flatmap; OTP's flatmap also holds
        // its size.
        assert_eq!(heap.young_mature_limit, 7);
        assert_eq!(heap.mature_otp_words(), 8);
        assert!(heap.mature_fits_otp(8));
        assert!(!heap.mature_fits_otp(7));

        // A fragment whose OTP copy takes two more words than DREAM's three.
        let at = heap.young_top;
        heap.reserve_fragment(3);
        heap.young[at..at + 3].copy_from_slice(&[
            RawWord::tuple_header(2),
            RawWord::nil(),
            RawWord::nil(),
        ]);
        heap.young_top += 3;
        heap.charge_fragment_surplus(2);
        assert_eq!(heap.fragment_otp_words(), 5);
        // The young usage counts the mature map's size word too.
        assert_eq!(heap.young_otp_words(), heap.young_top + 1 + 2);
        assert_eq!(
            heap.total_heap_otp_words(),
            heap.young.len() + 2 + heap.old.len()
        );

        // The minor collection absorbs the fragment and promotes the map, which
        // takes its surplus to the old heap; nothing is counted twice.
        heap.collect_minor(&mut roots, None);
        assert_eq!(roots[0].ptr_space(), SPACE_OLD);
        assert_eq!(heap.fragment_otp_words(), 0);
        assert_eq!(heap.old_top, 7);
        assert_eq!(heap.old_heap_words(), 8);
        assert_eq!(heap.mature_otp_words(), 0);

        heap.collect_full(&mut roots, None, false);
        assert_eq!(heap.old_heap_words(), 0);
        assert_eq!(heap.mature_otp_words(), 8);
    }

    #[test]
    fn a_message_copy_on_the_heap_counts_at_otp_size_until_a_collection() {
        let mut heap = RegionOwner::with_capacity(64, 0);
        heap.young[..3].copy_from_slice(&[
            RawWord::tuple_header(2),
            RawWord::nil(),
            RawWord::nil(),
        ]);
        heap.young_top = 3;
        let mark = heap.young_mark();
        // A copy whose OTP layout takes two more words, such as two references.
        heap.charge_heap_surplus(2);
        assert_eq!(heap.heap_top_otp_words(), 5);
        assert_eq!(heap.young_otp_words(), 5);
        assert!(heap.rewind_young(mark));
        assert_eq!(heap.heap_top_otp_words(), 3);

        heap.charge_heap_surplus(2);
        let mut roots = [RawWord::direct(TAG_TUPLE, SPACE_YOUNG, 0)];
        heap.collect_full(&mut roots, None, false);
        assert_eq!(heap.heap_top_otp_words(), 3);
    }

    /// A tuple of `refs` local references at the young top of `heap`, and its words.
    fn tuple_of_refs(heap: &mut RegionOwner, refs: usize) -> (RawWord, usize) {
        let start = heap.young_top;
        let mut at = start + 1 + refs;
        heap.young[start] = RawWord::tuple_header(refs);
        for i in 0..refs {
            heap.young[at] = RawWord::local_ref_header();
            heap.young[at + 1] = RawWord(i as u64);
            heap.young[start + 1 + i] = RawWord::direct(TAG_BOXED, SPACE_YOUNG, at);
            at += 2;
        }
        heap.young_top = at;
        (RawWord::direct(TAG_TUPLE, SPACE_YOUNG, start), at - start)
    }

    #[test]
    fn otp_object_words_is_how_a_copy_counts_each_object() {
        let mut heap = RegionOwner::with_capacity(64, 0);
        let (tuple, words) = tuple_of_refs(&mut heap, 3);
        let ref_hdr = heap.young[4].0;
        assert_eq!(
            crate::term_size::otp_object_words(ref_hdr),
            Some(3),
            "ERTS_REF_THING_SIZE"
        );
        // External identities are an `ExternalThing`: a pid four words, a reference
        // four with one id, five with two or three, six with four or five.
        let external = |flags: u64| dreamvm_core_word::HDR_EXTERNAL_ID | (flags << 7);
        let wide_ref = external(2 | (5 << 2) | (1 << 5));
        assert_eq!(
            dreamvm_core_word::erly_bridge::external_id_words(wide_ref),
            4
        );
        assert_eq!(crate::term_size::otp_object_words(external(0)), Some(4));
        assert_eq!(crate::term_size::otp_object_words(external(2)), Some(5));
        assert_eq!(
            crate::term_size::otp_object_words(external(2 | (1 << 2))),
            Some(4)
        );
        assert_eq!(
            crate::term_size::otp_object_words(external(2 | (2 << 2))),
            Some(5)
        );
        assert_eq!(
            crate::term_size::otp_object_words(external(2 | (4 << 2) | (1 << 5))),
            Some(6)
        );
        assert_eq!(crate::term_size::otp_object_words(wide_ref), Some(6));
        // The tuple's four words and three references at OTP's three.
        assert_eq!(heap.otp_copy_words(tuple), words + 3);
        assert_eq!(heap.otp_copy_words(tuple), 4 + 3 * 3);
    }

    #[test]
    fn surviving_and_promoted_external_identities_count_at_otp_size() {
        let mut heap = RegionOwner::with_capacity(64, 0);
        let external = |flags: u64| RawWord(dreamvm_core_word::HDR_EXTERNAL_ID | (flags << 7));
        // An external pid, a one-id reference and a five-id one: two, two and four
        // words here, four, four and six in OTP.
        heap.young[..12].copy_from_slice(&[
            RawWord::tuple_header(3),
            RawWord::direct(TAG_BOXED, SPACE_YOUNG, 4),
            RawWord::direct(TAG_BOXED, SPACE_YOUNG, 6),
            RawWord::direct(TAG_BOXED, SPACE_YOUNG, 8),
            external(0),
            RawWord(1),
            external(2 | (1 << 2)),
            RawWord(1),
            external(2 | (5 << 2) | (1 << 5)),
            RawWord(1),
            RawWord(2),
            RawWord(3),
        ]);
        heap.young_top = 12;
        let mut roots = [RawWord::direct(TAG_TUPLE, SPACE_YOUNG, 0)];
        heap.collect_full(&mut roots, None, false);
        assert_eq!(heap.young_mature_limit, 12);
        assert_eq!(heap.mature_otp_words(), 4 + 4 + 4 + 6);

        heap.collect_minor(&mut roots, None);
        assert_eq!(roots[0].ptr_space(), SPACE_OLD);
        assert_eq!(heap.old_heap_words(), 4 + 4 + 4 + 6);
    }

    #[test]
    fn a_message_copy_left_on_a_roomy_heap_counts_its_otp_surplus() {
        let mut heap = RegionOwner::with_capacity(1024, 0);
        let free_before = heap.heap_free_words(0);
        let (tuple, words) = tuple_of_refs(&mut heap, 10);
        // Counted by the copy, and measured: both charge the heap block, whatever
        // the room, and no fragment.
        heap.place_message_as_otp(tuple, words, Some(10), free_before, false);
        assert_eq!(heap.heap_top_otp_words(), words + 10);
        assert_eq!(heap.fragment_otp_words(), 0);

        let mut measured = RegionOwner::with_capacity(1024, 0);
        let free_before = measured.heap_free_words(0);
        let (tuple, words) = tuple_of_refs(&mut measured, 10);
        measured.place_message_as_otp(tuple, words, None, free_before, false);
        assert_eq!(measured.heap_top_otp_words(), words + 10);
    }

    #[test]
    fn a_message_copy_that_fits_only_at_dream_size_is_a_fragment_at_otp_size() {
        let (mut heap, words) = {
            let mut probe = RegionOwner::with_capacity(64, 0);
            let (_, words) = tuple_of_refs(&mut probe, 10);
            (RegionOwner::with_capacity(words + 5, 0), words)
        };
        let free_before = heap.heap_free_words(0);
        let (tuple, _) = tuple_of_refs(&mut heap, 10);
        heap.place_message_as_otp(tuple, words, Some(10), free_before, false);
        assert_eq!(heap.fragment_otp_words(), words + 10);
        assert_eq!(heap.heap_free_words(0), free_before);
    }
}
