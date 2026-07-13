//! Node-global process-alias table (`erlang:alias/0,1`, the OTP 24+ alias-ref
//! send target, and the `[alias|Ref]` reply tag).
//!
//! # Why this is node-global, not per-scheduler
//!
//! In BEAM a process alias is a `reference()` that resolves to a single owning
//! process for the whole node. A message sent to an alias ref
//! (`AliasRef ! Msg`, `erlang:send(AliasRef, Msg)`, or the OTP `gen` reply tag
//! `[alias|Ref]`) is delivered to that owner's mailbox regardless of which
//! scheduler thread the sender runs on. The alias->owner mapping is a node-wide
//! structure (`erts/emulator/beam/erl_proc_sig_queue.c` alias handling), exactly
//! like the registered-name table.
//!
//! DREAM runs N scheduler threads, each owning its own [`crate::ProcessTable`].
//! The alias table must NOT be split that way: an alias created by a process
//! homed on scheduler A must resolve from a send running on scheduler B. Unlike a
//! pid (whose home scheduler is encoded in the pid, so `op_send` / exit / link /
//! monitor route cross-scheduler), an alias ref carries no home encoding -- the
//! table itself must be shared so any scheduler can resolve it to the owner pid,
//! then route the message to that pid's home (the chunk-5d cross-scheduler send
//! seam).
//!
//! This is the K-A chunk 5e bug: Elixir's `Task.async` replies to an ALIAS (the
//! `Task` `ref` field is `:erlang.alias(pid)`), so `send(alias, {ref, result})`
//! from a stolen task on a sibling scheduler resolved the alias against the
//! sibling's EMPTY per-scheduler table -> the reply was silently dropped and
//! `Task.await` saw only the monitor `DOWN` -> `(EXIT) normal`, crashing
//! `mix compile`'s parallel protocol consolidation at N>1.
//!
//! The fix mirrors the chunk-5c name registry: one shared
//! [`SharedAliasRegistry`] behind an `Arc<RwLock<_>>`, installed into every
//! sibling `ProcessTable` at construction, exactly as the siblings already share
//! the `Arc<PidGenerator>`, `Arc<AtomTable>`, and the node-global name registry.
//! At N=1 the single table keeps its own registry and behaviour is byte-identical.
//!
//! # Two kinds of alias target (v0.8 R1)
//!
//! A ref usually aliases a *process*: the value is a [`ErlPid`], and a send
//! resolves to that pid and enqueues into its mailbox (the BEAM path above). The
//! v0.8 native boundary adds a second kind -- a *channel* alias, whose value is a
//! [`CompletionSender`] wired to an off-VM caller's reply channel. A Rust
//! `call`/`eval` registers a channel alias so the reply term flows back to the
//! waiting caller instead of a process mailbox; the send resolves it, hands the
//! (off-heap) reply term to the channel, and unregisters the alias in one step,
//! so a late second reply resolves to nothing and drops -- the same silent-drop
//! hygiene BEAM applies to a deactivated reply tag. Channel aliases are never
//! BEAM-visible: no BEAM code mints or observes one, so pure-BEAM alias semantics
//! are unchanged. See the "Native selective receive" section of
//! `docs/design/native-boundary-substrate.md` for the reply path that consumes
//! these aliases.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, RwLock};

use dreamvm_term::Term;
use erly_symbols::{Pid as ErlPid, Ref as ErlRef};

/// The shared handle every sibling `ProcessTable` holds. Cloning it is a cheap
/// `Arc::clone`; all clones observe one another's writes under the lock.
pub type SharedAliasRegistry = Arc<RwLock<AliasRegistry>>;

/// Create a fresh, empty shared alias registry.
///
/// `ProcessTable::new` / `with_arc_pid_gen` each call this for a standalone
/// table; `Scheduler::new_sibling` instead clones the primary's handle so all
/// N tables share one node-global alias table.
pub fn new_shared() -> SharedAliasRegistry {
    Arc::new(RwLock::new(AliasRegistry::default()))
}

/// A one-shot, non-blocking sender for an off-VM reply term (v0.8 R1).
///
/// The off-VM `call`/`eval` path registers a [`AliasTarget::Channel`] alias so a
/// reply sent to that alias -- by native code or the eval helper, running on the
/// scheduler thread -- is routed back to the waiting caller instead of a process
/// mailbox. The concrete channel (a `tokio` oneshot in the scheduler / host
/// layer) is captured behind this boxed closure so `dreamvm-process` stays
/// `tokio`-free: the layer that owns the runtime constructs the sender; this
/// layer only invokes it. It mirrors how the scheduler installs the trap
/// completion-wake closure into a table without this crate depending on tokio.
///
/// It is `FnOnce`: a channel alias carries exactly one reply, after which the
/// alias unregisters and any later reply drops.
///
/// `Send + Sync` because the whole registry is shared across scheduler threads
/// behind an `Arc<RwLock<_>>` ([`SharedAliasRegistry`]); the reply channels this
/// wraps (e.g. `tokio::sync::oneshot::Sender`) are themselves `Send + Sync`.
pub struct CompletionSender(Box<dyn FnOnce(dreamvm_term::OffHeapTerm) + Send + Sync>);

impl CompletionSender {
    /// Wrap a non-blocking, one-shot send closure. The scheduler / host layer
    /// builds this around its reply channel (e.g. `tokio::sync::oneshot::Sender`)
    /// so the runtime dependency never reaches this crate.
    pub fn new(send: impl FnOnce(dreamvm_term::OffHeapTerm) + Send + Sync + 'static) -> Self {
        Self(Box::new(send))
    }

    /// Hand the reply term to the channel. Non-blocking; a dropped receiver (the
    /// caller gave up) is a silent no-op, matching BEAM's drop of a reply to a
    /// departed process.
    pub fn send(self, term: Term) {
        (self.0)(dreamvm_term::OffHeapTerm::detach(&term))
    }
}

impl fmt::Debug for CompletionSender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CompletionSender(..)")
    }
}

/// What an alias ref resolves to.
///
/// `Pid` is the ordinary BEAM alias bound by `erlang:alias/0,1`; a send delivers
/// to that process's mailbox. `Channel` is the off-VM reply route (R1); a send
/// hands the reply term to a waiting caller's channel. Only `Pid` is ever
/// BEAM-visible.
#[derive(Debug)]
pub enum AliasTarget {
    /// An ordinary BEAM alias: the ref resolves to an owning process and a send
    /// delivers to that process's mailbox.
    Pid(ErlPid),
    /// The off-VM reply route (R1): the ref resolves to a waiting caller's reply
    /// channel and a send hands the reply term to it. Never BEAM-visible.
    Channel(CompletionSender),
}

/// The node-global alias table: alias `ErlRef` -> [`AliasTarget`].
#[derive(Debug, Default)]
pub struct AliasRegistry {
    alias_to_target: HashMap<ErlRef, AliasTarget>,
    /// The subset of live aliases created as *priority aliases*
    /// (`erlang:alias([priority])`, OTP 28+ / EEP-76). A message sent to one of
    /// these via `erlang:send(Alias, Msg, [priority])` is inserted at the head of
    /// the receiver's mailbox (ahead of ordinary messages, FIFO within the
    /// priority class) rather than at the tail. An ordinary alias is absent from
    /// this set, so priority membership is a pure additive overlay on the
    /// existing target map -- an ordinary alias behaves byte-identically. Only
    /// `Pid` aliases are ever priority aliases (channel aliases are not
    /// BEAM-visible).
    priority_aliases: HashSet<ErlRef>,
}

impl AliasRegistry {
    /// Record `alias` -> `owner`. A re-insert of the same alias overwrites
    /// (BEAM's `erlang:alias/0` mints a fresh ref each call, so collisions do not
    /// occur in practice; overwrite keeps the op total).
    pub fn insert(&mut self, alias: ErlRef, owner: ErlPid) {
        self.alias_to_target.insert(alias, AliasTarget::Pid(owner));
    }

    /// Record `alias` -> `owner` AND mark it a *priority alias* (EEP-76). Used by
    /// `erlang:alias([priority])`. A subsequent `erlang:send(alias, Msg,
    /// [priority])` inserts the message ahead of ordinary mailbox traffic.
    pub fn insert_priority(&mut self, alias: ErlRef, owner: ErlPid) {
        self.alias_to_target
            .insert(alias.clone(), AliasTarget::Pid(owner));
        self.priority_aliases.insert(alias);
    }

    /// Record `alias` -> a channel reply route (v0.8 R1). Used by the off-VM
    /// `call`/`eval` path to register where a reply to `alias` should flow. Never
    /// a priority alias (channel aliases are not BEAM-visible).
    pub fn insert_channel(&mut self, alias: ErlRef, sender: CompletionSender) {
        self.alias_to_target
            .insert(alias, AliasTarget::Channel(sender));
    }

    /// Whether `alias` is a live priority alias (created with `[priority]`).
    pub fn is_priority(&self, alias: &ErlRef) -> bool {
        self.priority_aliases.contains(alias)
    }

    /// Resolve an alias ref to its owner pid, if it is a live *process* alias.
    ///
    /// A channel alias (the off-VM reply route) is never a BEAM-visible pid
    /// target, so pid resolution -- send routing, `is_alive` / demonitor liveness
    /// checks -- skips it and answers `None`.
    pub fn get(&self, alias: &ErlRef) -> Option<ErlPid> {
        match self.alias_to_target.get(alias) {
            Some(AliasTarget::Pid(owner)) => Some(owner.clone()),
            Some(AliasTarget::Channel(_)) | None => None,
        }
    }

    /// Take the channel sender for `alias`, if it is a live *channel* alias,
    /// unregistering it in the same step (a channel reply route is one-shot).
    ///
    /// A live `Pid` alias, or an absent alias, is left untouched and answers
    /// `None`. This is the cold off-VM path: the hot BEAM `Pid` send resolves via
    /// [`Self::get`] and never reaches here. Because taking the sender is the
    /// unregister, a late second reply resolves to nothing and drops silently.
    pub fn take_channel(&mut self, alias: &ErlRef) -> Option<CompletionSender> {
        match self.alias_to_target.get(alias) {
            Some(AliasTarget::Channel(_)) => {}
            Some(AliasTarget::Pid(_)) | None => return None,
        }
        // Keep the op total even though channel aliases are never priority.
        self.priority_aliases.remove(alias);
        match self.alias_to_target.remove(alias) {
            Some(AliasTarget::Channel(sender)) => Some(sender),
            _ => None,
        }
    }

    /// Remove a single alias (`erlang:unalias/1` or demonitor-with-flush).
    /// Returns the owner pid it was bound to for a process alias, if present. The
    /// priority-alias flag is cleared with it (a deactivated alias is neither
    /// active nor priority). A channel alias removed here (unalias never targets
    /// one) drops with no pid to report.
    pub fn remove(&mut self, alias: &ErlRef) -> Option<ErlPid> {
        self.priority_aliases.remove(alias);
        match self.alias_to_target.remove(alias) {
            Some(AliasTarget::Pid(owner)) => Some(owner),
            Some(AliasTarget::Channel(_)) | None => None,
        }
    }

    /// Drop every *process* alias owned by `owner` (process-exit / halt cleanup).
    /// Mirrors the per-table `alias_table.retain(|_, o| o != pid)` sweep, and
    /// clears the priority-alias flag for every alias it drops. Channel aliases
    /// have no owning process, so an exit never sweeps them (they unregister on
    /// reply or when the off-VM caller drops).
    pub fn remove_owned_by(&mut self, owner: &ErlPid) {
        self.priority_aliases.retain(|alias| {
            matches!(self.alias_to_target.get(alias), Some(AliasTarget::Pid(o)) if o != owner)
        });
        self.alias_to_target.retain(|_alias, target| match target {
            AliasTarget::Pid(o) => o != owner,
            AliasTarget::Channel(_) => true,
        });
    }

    /// Number of live aliases (test/introspection helper).
    pub fn len(&self) -> usize {
        self.alias_to_target.len()
    }

    /// Whether the table holds no aliases.
    pub fn is_empty(&self) -> bool {
        self.alias_to_target.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn node() -> erly_symbols::Atom {
        "nonode@nohost".parse().expect("valid node atom")
    }

    fn pid(id: u32) -> ErlPid {
        ErlPid::new(node(), id, 0, 0)
    }

    fn alias_ref(n: u32) -> ErlRef {
        ErlRef::new(node(), 0, &[n, 0, 0]).expect("valid ref")
    }

    /// A channel alias is not a *process* alias: pid resolution (the BEAM send /
    /// liveness path) skips it, so no BEAM code can observe or route to it -- yet
    /// it is still a live alias entry.
    #[test]
    fn channel_alias_is_not_a_pid_target() {
        let mut reg = AliasRegistry::default();
        let a = alias_ref(1);
        reg.insert_channel(a.clone(), CompletionSender::new(|_term| {}));
        assert_eq!(
            reg.get(&a),
            None,
            "a channel alias must not resolve as a pid"
        );
        assert!(!reg.is_empty(), "but it is a live alias");
    }

    /// (b) A reply sent to a channel alias reaches the channel, and taking the
    /// sender unregisters the alias in the same step.
    #[test]
    fn channel_alias_receives_term_and_unregisters() {
        let sink: Arc<Mutex<Vec<dreamvm_term::OffHeapTerm>>> = Arc::new(Mutex::new(Vec::new()));
        let mut reg = AliasRegistry::default();
        let a = alias_ref(2);

        let sink_w = Arc::clone(&sink);
        reg.insert_channel(
            a.clone(),
            CompletionSender::new(move |term| sink_w.lock().expect("sink lock").push(term)),
        );
        assert_eq!(reg.len(), 1);

        let sender = reg.take_channel(&a).expect("a channel alias resolves once");
        sender.send(Term::from(42i64));

        assert_eq!(
            *sink.lock().expect("sink lock"),
            vec![dreamvm_term::OffHeapTerm::detach(&Term::from(42i64))],
            "the reply term reached the channel"
        );
        assert!(reg.is_empty(), "taking the sender unregistered the alias");
        assert_eq!(reg.get(&a), None);
    }

    /// (c) A late second reply to a spent channel alias finds nothing and drops.
    #[test]
    fn late_reply_to_spent_channel_alias_drops_silently() {
        let sink: Arc<Mutex<Vec<dreamvm_term::OffHeapTerm>>> = Arc::new(Mutex::new(Vec::new()));
        let mut reg = AliasRegistry::default();
        let a = alias_ref(3);

        let sink_w = Arc::clone(&sink);
        reg.insert_channel(
            a.clone(),
            CompletionSender::new(move |term| sink_w.lock().expect("sink lock").push(term)),
        );

        reg.take_channel(&a)
            .expect("first reply resolves")
            .send(Term::from(1i64));
        assert!(
            reg.take_channel(&a).is_none(),
            "a spent channel alias resolves to nothing"
        );
        assert_eq!(
            sink.lock().expect("sink lock").len(),
            1,
            "only the first reply was delivered"
        );
    }

    /// `take_channel` leaves a live *process* alias untouched -- the hot BEAM
    /// send path never disturbs a pid alias through the channel arm.
    #[test]
    fn take_channel_leaves_pid_alias_untouched() {
        let mut reg = AliasRegistry::default();
        let a = alias_ref(4);
        reg.insert(a.clone(), pid(10));
        assert!(
            reg.take_channel(&a).is_none(),
            "a pid alias is not a channel alias"
        );
        assert_eq!(reg.get(&a), Some(pid(10)), "and it stays registered");
    }

    /// Process exit sweeps only pid aliases; a channel alias has no owning
    /// process and survives `remove_owned_by`.
    #[test]
    fn remove_owned_by_leaves_channel_aliases() {
        let mut reg = AliasRegistry::default();
        let pid_alias = alias_ref(5);
        let chan_alias = alias_ref(6);
        reg.insert(pid_alias.clone(), pid(20));
        reg.insert_channel(chan_alias.clone(), CompletionSender::new(|_| {}));

        reg.remove_owned_by(&pid(20));

        assert_eq!(reg.get(&pid_alias), None, "the owner's pid alias was swept");
        assert!(
            reg.take_channel(&chan_alias).is_some(),
            "the channel alias survived the owner's exit"
        );
    }
}
