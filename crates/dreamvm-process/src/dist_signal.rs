//! Production order of one scheduler's outbound distribution signals.
//!
//! Every category of remote signal (send, link, exit, monitor, ...) parks on
//! its own typed queue, because each queue carries its own allocation-complete
//! prepare/commit contract and its own selective withdrawal. The queues alone
//! lose the order in which one process produced its signals. OTP keeps one FIFO
//! per distribution entry, so `exit(R, kill), R ! go` must reach the wire as
//! EXIT2 then SEND.
//!
//! Each record is therefore stamped from one per-scheduler counter at the
//! moment it is committed, and [`DistOutboxClaim`] merges the category queues
//! back into stamp order when the node driver claims them. Stamps are only
//! comparable inside one claim; two schedulers never compare theirs.

use std::iter::Peekable;

use dreamvm_resources::OwnedBatchDrain;

use crate::table::{
    PendingDistDemonitor, PendingDistExit, PendingDistGroupLeader, PendingDistLink,
    PendingDistLinkExit, PendingDistMonitor, PendingDistRelationshipNoproc,
    PendingDistSpawnMonitor, PendingDistSpawnReply, PendingDistSpawnRequest, PendingDistUnlink,
    PendingOffVmRemoteChannelDemonitor, PendingOffVmRemoteChannelMonitor,
};

/// Position of one signal in its scheduler's production order.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct DistSignalSeq(u64);

impl DistSignalSeq {
    /// Placeholder carried by a prepared entry until its commit stamps it.
    pub(crate) const UNSTAMPED: Self = Self(0);

    /// The first stamp a scheduler hands out.
    pub(crate) const FIRST: u64 = 1;

    pub(crate) fn from_counter(counter: u64) -> Self {
        Self(counter)
    }
}

/// One queued record and the position at which its producer committed it.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct Stamped<T> {
    seq: DistSignalSeq,
    entry: T,
}

impl<T> Stamped<T> {
    pub(crate) fn new(seq: DistSignalSeq, entry: T) -> Self {
        Self { seq, entry }
    }

    /// Wrap an entry that a prepared batch holds until its commit stamps it.
    pub(crate) fn unstamped(entry: T) -> Self {
        Self::new(DistSignalSeq::UNSTAMPED, entry)
    }

    pub(crate) fn restamp(&mut self, seq: DistSignalSeq) {
        self.seq = seq;
    }

    /// Where the producer committed this record.
    #[must_use]
    pub fn seq(&self) -> DistSignalSeq {
        self.seq
    }

    /// Drop the stamp once the record has been merged into order.
    #[must_use]
    pub fn into_entry(self) -> T {
        self.entry
    }
}

impl<T> std::ops::Deref for Stamped<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.entry
    }
}

impl<T> std::ops::DerefMut for Stamped<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.entry
    }
}

/// Declare the claim, its signal enum, and the stamp-ordered merge from one
/// table, so a category cannot be added to one and forgotten in another.
macro_rules! dist_outbox_categories {
    ($( $bit:literal $field:ident $take:ident $variant:ident : $iter:ty => $item:ty ),+ $(,)?) => {
        /// One scheduler's outbound distribution work, merged back into the
        /// order its processes produced it.
        ///
        /// `S` and `L` are the send and spawn-link payloads, which the node
        /// driver detaches before a worker scheduler hands a claim across
        /// threads. Dropping a claim drops its unrouted signals.
        #[doc(hidden)]
        #[must_use = "a claimed outbox is a batch of signals that must be routed"]
        pub struct DistOutboxClaim<S, L> {
            pub(crate) mask: u32,
            $( pub(crate) $field: Peekable<$iter>, )+
        }

        /// One outbound distribution signal, unwrapped from its stamp.
        #[doc(hidden)]
        pub enum DistSignal<S, L> {
            $( $variant($item), )+
        }

        impl<S, L> DistOutboxClaim<S, L> {
            pub(crate) fn peek_seq(&mut self, bit: u32) -> Option<DistSignalSeq> {
                match bit {
                    $( $bit => self.$field.peek().map(Stamped::seq), )+
                    _ => None,
                }
            }

            fn pop(&mut self, bit: u32) -> Option<DistSignal<S, L>> {
                match bit {
                    $( $bit => self.$field.next().map(|stamped| DistSignal::$variant(stamped.into_entry())), )+
                    _ => None,
                }
            }

            /// The bit of the non-empty category whose head was produced first.
            pub(crate) fn earliest(&mut self) -> Option<u32> {
                let mut earliest: Option<(DistSignalSeq, u32)> = None;
                let mut remaining = self.mask;
                while remaining != 0 {
                    let bit = remaining.trailing_zeros();
                    remaining &= remaining - 1;
                    if let Some(seq) = self.peek_seq(bit)
                        && earliest.is_none_or(|(best, _)| seq < best)
                    {
                        earliest = Some((seq, bit));
                    }
                }
                earliest.map(|(_, bit)| bit)
            }
        }

        impl<S, L> DistOutboxClaim<S, L> {
            #[allow(clippy::too_many_arguments, reason = "one argument per category queue")]
            pub(crate) fn new($( $field: $iter, )+) -> Self {
                let mut mask = 0;
                $( if $field.len() != 0 { mask |= 1 << $bit; } )+
                Self { mask, $( $field: $field.peekable(), )+ }
            }

            $(
                /// Drain one category from the claim, leaving the others.
                ///
                /// Test support: production routes the merged
                /// [`Self::next_signal`] order and never one category alone.
                #[doc(hidden)]
                pub fn $take(&mut self) -> Vec<Stamped<$item>> {
                    let taken = self.$field.by_ref().collect();
                    self.mask &= !(1 << $bit);
                    taken
                }
            )+
        }
    };
}

dist_outbox_categories! {
    0 sends take_sends Send : std::vec::IntoIter<Stamped<S>> => S,
    1 monitors take_monitors Monitor : std::vec::IntoIter<Stamped<PendingDistMonitor>> => PendingDistMonitor,
    2 demonitors take_demonitors Demonitor : OwnedBatchDrain<Stamped<PendingDistDemonitor>> => PendingDistDemonitor,
    3 links take_links Link : std::vec::IntoIter<Stamped<PendingDistLink>> => PendingDistLink,
    4 unlinks take_unlinks Unlink : std::vec::IntoIter<Stamped<PendingDistUnlink>> => PendingDistUnlink,
    5 group_leaders take_group_leaders GroupLeader : std::vec::IntoIter<Stamped<PendingDistGroupLeader>> => PendingDistGroupLeader,
    6 exits take_exits Exit : std::vec::IntoIter<Stamped<PendingDistExit>> => PendingDistExit,
    7 link_exits take_link_exits LinkExit : OwnedBatchDrain<Stamped<PendingDistLinkExit>> => PendingDistLinkExit,
    8 relationship_noprocs take_relationship_noprocs RelationshipNoproc : OwnedBatchDrain<Stamped<PendingDistRelationshipNoproc>> => PendingDistRelationshipNoproc,
    9 spawn_requests take_spawn_requests SpawnRequest : std::vec::IntoIter<Stamped<PendingDistSpawnRequest>> => PendingDistSpawnRequest,
    10 spawn_replies take_spawn_replies SpawnReply : OwnedBatchDrain<Stamped<PendingDistSpawnReply>> => PendingDistSpawnReply,
    11 spawn_links take_spawn_links SpawnLink : std::vec::IntoIter<Stamped<L>> => L,
    12 spawn_monitors take_spawn_monitors SpawnMonitor : std::vec::IntoIter<Stamped<PendingDistSpawnMonitor>> => PendingDistSpawnMonitor,
    13 off_vm_monitors take_off_vm_monitors OffVmMonitor : std::vec::IntoIter<Stamped<PendingOffVmRemoteChannelMonitor>> => PendingOffVmRemoteChannelMonitor,
    14 off_vm_demonitors take_off_vm_demonitors OffVmDemonitor : std::vec::IntoIter<Stamped<PendingOffVmRemoteChannelDemonitor>> => PendingOffVmRemoteChannelDemonitor,
}

impl<S, L> DistOutboxClaim<S, L> {
    /// Whether an unstarted distributed-spawn request is still waiting.
    #[must_use]
    pub fn holds_spawn_requests(&self) -> bool {
        self.mask & (1 << 9) != 0
    }

    /// Whether every signal has been taken.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.mask == 0
    }

    /// Take the signal its scheduler produced first.
    ///
    /// A claim that holds one category pops it without comparing stamps; the
    /// common send-only and request-reply batches never pay for the merge.
    pub fn next_signal(&mut self) -> Option<DistSignal<S, L>> {
        let bit = match self.mask.count_ones() {
            0 => return None,
            1 => self.mask.trailing_zeros(),
            _ => self.earliest()?,
        };
        let signal = self.pop(bit);
        if self.peek_seq(bit).is_none() {
            self.mask &= !(1 << bit);
        }
        signal
    }
}

impl<S, L> DistOutboxClaim<S, L> {
    /// Convert the send and spawn-link payloads, keeping every stamp.
    ///
    /// The node driver detaches those two payloads before a worker scheduler
    /// hands its claim to the coordinator thread.
    pub fn map_payloads<S2, L2>(
        self,
        mut send: impl FnMut(S) -> S2,
        mut link: impl FnMut(L) -> L2,
    ) -> DistOutboxClaim<S2, L2> {
        let Self {
            mask,
            sends,
            monitors,
            demonitors,
            links,
            unlinks,
            group_leaders,
            exits,
            link_exits,
            relationship_noprocs,
            spawn_requests,
            spawn_replies,
            spawn_links,
            spawn_monitors,
            off_vm_monitors,
            off_vm_demonitors,
        } = self;
        let sends = sends
            .map(|stamped| Stamped::new(stamped.seq(), send(stamped.into_entry())))
            .collect::<Vec<_>>()
            .into_iter()
            .peekable();
        let spawn_links = spawn_links
            .map(|stamped| Stamped::new(stamped.seq(), link(stamped.into_entry())))
            .collect::<Vec<_>>()
            .into_iter()
            .peekable();
        DistOutboxClaim {
            mask,
            sends,
            monitors,
            demonitors,
            links,
            unlinks,
            group_leaders,
            exits,
            link_exits,
            relationship_noprocs,
            spawn_requests,
            spawn_replies,
            spawn_links,
            spawn_monitors,
            off_vm_monitors,
            off_vm_demonitors,
        }
    }
}

impl<S, L> DistOutboxClaim<S, L> {
    /// Drop the link and monitor setups whose local process already exited.
    ///
    /// A process that died after queueing a setup has already walked its
    /// relationships, and the setup never reached the wire, so there is no
    /// connection state to clean up. Only the scheduler that owns the process
    /// can answer liveness, so its driver filters before the claim leaves it.
    pub fn retain_live_setups(
        &mut self,
        mut link_alive: impl FnMut(&PendingDistLink) -> bool,
        mut monitor_alive: impl FnMut(&PendingDistMonitor) -> bool,
    ) {
        let links = std::mem::replace(&mut self.links, Vec::new().into_iter().peekable());
        self.links = links
            .filter(|stamped| link_alive(stamped))
            .collect::<Vec<_>>()
            .into_iter()
            .peekable();
        let monitors = std::mem::replace(&mut self.monitors, Vec::new().into_iter().peekable());
        self.monitors = monitors
            .filter(|stamped| monitor_alive(stamped))
            .collect::<Vec<_>>()
            .into_iter()
            .peekable();
        for (bit, empty) in [
            (3, self.links.peek().is_none()),
            (1, self.monitors.peek().is_none()),
        ] {
            if empty {
                self.mask &= !(1 << bit);
            }
        }
    }
}
