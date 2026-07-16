//! VM-wide process aliases and native completion aliases.
//!
//! A BEAM process alias is a reference that resolves to one owning process
//! regardless of which scheduler handles the send. Sibling
//! [`crate::ProcessTable`] values therefore share one [`AliasRegistry`]; an alias
//! cannot be resolved correctly by consulting only the receiver table's local
//! process records.
//!
//! Most aliases target an [`ErlPid`] and follow BEAM's `erlang:alias/0,1` and
//! `[alias|Ref]` semantics. The native boundary also uses one-shot channel
//! aliases to route an off-VM `call` or `eval` reply. Resolving a channel alias
//! consumes it and hands an off-heap term to [`CompletionSender`]. Channel
//! aliases are not visible to BEAM code, so they do not change ordinary alias
//! behavior.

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

/// A one-shot, non-blocking sender for an off-VM completion.
///
/// The off-VM call, eval, and wait paths register an [`AliasTarget::Channel`]
/// alias so a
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
pub struct CompletionSender {
    send:
        Box<dyn FnOnce(Result<dreamvm_term::OffHeapTerm, dreamvm_term::OffHeapTerm>) + Send + Sync>,
    /// Local call-monitor bookkeeping. Keeping the target beside its one-shot
    /// route avoids a second alias-keyed map in [`AliasRegistry`].
    monitor_target: Option<ErlPid>,
}

impl CompletionSender {
    /// Wrap a non-blocking, one-shot send closure. The scheduler / host layer
    /// builds this around its reply channel (e.g. `tokio::sync::oneshot::Sender`)
    /// so the runtime dependency never reaches this crate.
    pub fn new(send: impl FnOnce(dreamvm_term::OffHeapTerm) + Send + Sync + 'static) -> Self {
        Self {
            send: Box::new(move |result| {
                if let Ok(reply) = result {
                    send(reply);
                }
            }),
            monitor_target: None,
        }
    }

    /// Wrap a one-shot sender that distinguishes an ordinary reply from the
    /// exact reason reported when a monitored process exits.
    ///
    /// This is the off-VM equivalent of a BEAM caller receiving either
    /// `{Tag, Reply}` or `{'DOWN', MonitorRef, process, Server, Reason}`. Eval
    /// routes use [`Self::new`] because their transient runner owns a different
    /// outcome protocol and cannot produce a server-down completion.
    pub fn new_monitored(
        send: impl FnOnce(Result<dreamvm_term::OffHeapTerm, dreamvm_term::OffHeapTerm>)
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            send: Box::new(send),
            monitor_target: None,
        }
    }

    /// Hand the reply term to the channel. Non-blocking; a dropped receiver (the
    /// caller gave up) is a silent no-op, matching BEAM's drop of a reply to a
    /// departed process.
    pub fn send(self, term: Term) {
        (self.send)(Ok(dreamvm_term::OffHeapTerm::detach(&term)))
    }

    /// Complete a monitored off-VM call with the server's BEAM exit reason.
    pub fn server_down(self, reason: Term) {
        (self.send)(Err(dreamvm_term::OffHeapTerm::detach(&reason)))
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
/// to that process's mailbox. `Channel` is an off-VM completion route; a send
/// hands the term to the waiting operation's channel. Only `Pid` is ever
/// BEAM-visible.
#[derive(Debug)]
pub enum AliasTarget {
    /// An ordinary BEAM alias: the ref resolves to an owning process and a send
    /// delivers to that process's mailbox.
    Pid(ErlPid),
    /// The off-VM completion route: the ref resolves to a waiting operation's
    /// channel and a send hands the term to it. Never BEAM-visible.
    Channel(CompletionSender),
}

/// The node-global alias table: alias `ErlRef` -> [`AliasTarget`].
#[derive(Debug, Default)]
pub struct AliasRegistry {
    alias_to_target: HashMap<ErlRef, AliasTarget>,
    /// Monitored off-VM channel routes indexed by target, so process exit can
    /// complete every operation watching that process without scanning
    /// unrelated aliases. The matching forward edge lives on the channel entry
    /// itself; completion and cancellation therefore do not maintain a second
    /// alias-keyed map.
    channel_monitors_by_target: HashMap<ErlPid, HashSet<ErlRef>>,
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
        self.remove_channel_monitor(&alias);
        self.alias_to_target.insert(alias, AliasTarget::Pid(owner));
    }

    /// Record `alias` -> `owner` AND mark it a *priority alias* (EEP-76). Used by
    /// `erlang:alias([priority])`. A subsequent `erlang:send(alias, Msg,
    /// [priority])` inserts the message ahead of ordinary mailbox traffic.
    pub fn insert_priority(&mut self, alias: ErlRef, owner: ErlPid) {
        self.remove_channel_monitor(&alias);
        self.alias_to_target
            .insert(alias.clone(), AliasTarget::Pid(owner));
        self.priority_aliases.insert(alias);
    }

    /// Record `alias` -> a channel completion route. Off-VM calls, evals, and
    /// waits use these routes instead of a process mailbox. Never a priority
    /// alias (channel aliases are not BEAM-visible).
    pub fn insert_channel(&mut self, alias: ErlRef, sender: CompletionSender) {
        self.remove_channel_monitor(&alias);
        self.alias_to_target
            .insert(alias, AliasTarget::Channel(sender));
    }

    /// Record a channel alias and bind its terminal lifetime to `target`.
    /// Completion, cancellation, and target exit all consume the same alias
    /// entry, so exactly one outcome wins.
    pub fn insert_monitored_channel(
        &mut self,
        alias: ErlRef,
        target: ErlPid,
        mut sender: CompletionSender,
    ) {
        self.remove_channel_monitor(&alias);
        sender.monitor_target = Some(target.clone());
        self.alias_to_target
            .insert(alias.clone(), AliasTarget::Channel(sender));
        self.channel_monitors_by_target
            .entry(target)
            .or_default()
            .insert(alias);
    }

    /// Whether `alias` is a live priority alias (created with `[priority]`).
    pub fn is_priority(&self, alias: &ErlRef) -> bool {
        self.priority_aliases.contains(alias)
    }

    /// Resolve an alias ref to its owner pid, if it is a live *process* alias.
    ///
    /// A channel alias (the off-VM completion route) is never a BEAM-visible pid
    /// target, so pid resolution -- send routing, `is_alive` / demonitor liveness
    /// checks -- skips it and answers `None`.
    pub fn get(&self, alias: &ErlRef) -> Option<ErlPid> {
        match self.alias_to_target.get(alias) {
            Some(AliasTarget::Pid(owner)) => Some(owner.clone()),
            Some(AliasTarget::Channel(_)) | None => None,
        }
    }

    /// Take the channel sender for `alias`, if it is a live *channel* alias,
    /// unregistering it in the same step (a channel completion route is
    /// one-shot).
    ///
    /// A live `Pid` alias, or an absent alias, is left untouched and answers
    /// `None`. This is the cold off-VM path: the hot BEAM `Pid` send resolves via
    /// [`Self::get`] and never reaches here. Because taking the sender is the
    /// unregister, a late second completion resolves to nothing and drops
    /// silently.
    pub fn take_channel(&mut self, alias: &ErlRef) -> Option<CompletionSender> {
        let mut sender = match self.alias_to_target.remove(alias) {
            Some(AliasTarget::Channel(sender)) => sender,
            Some(target @ AliasTarget::Pid(_)) => {
                // `take_channel` is also a public total operation. Restore a
                // process alias unchanged if a caller asks about the wrong
                // kind of alias.
                self.alias_to_target.insert(alias.clone(), target);
                return None;
            }
            None => return None,
        };
        self.remove_channel_monitor_target(alias, sender.monitor_target.take());
        Some(sender)
    }

    /// Whether `alias` is currently a live off-VM channel route.
    pub fn contains_channel(&self, alias: &ErlRef) -> bool {
        matches!(
            self.alias_to_target.get(alias),
            Some(AliasTarget::Channel(_))
        )
    }

    /// Remove a single alias (`erlang:unalias/1` or demonitor-with-flush).
    /// Returns the owner pid it was bound to for a process alias, if present. The
    /// priority-alias flag is cleared with it (a deactivated alias is neither
    /// active nor priority). A channel alias removed here (unalias never targets
    /// one) drops with no pid to report.
    pub fn remove(&mut self, alias: &ErlRef) -> Option<ErlPid> {
        self.priority_aliases.remove(alias);
        self.remove_channel_monitor(alias);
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

    /// Consume every monitored channel alias watching `target`.
    ///
    /// The caller invokes the returned senders after releasing the registry
    /// lock. User-owned wakeups therefore never run while the node-global alias
    /// table is locked.
    pub fn take_channel_monitors(&mut self, target: &ErlPid) -> Vec<CompletionSender> {
        let aliases = self
            .channel_monitors_by_target
            .remove(target)
            .unwrap_or_default();
        let mut senders = Vec::with_capacity(aliases.len());
        for alias in aliases {
            if let Some(AliasTarget::Channel(sender)) = self.alias_to_target.remove(&alias) {
                senders.push(sender);
            }
        }
        senders
    }

    fn remove_channel_monitor(&mut self, alias: &ErlRef) {
        let target = match self.alias_to_target.get_mut(alias) {
            Some(AliasTarget::Channel(sender)) => sender.monitor_target.take(),
            Some(AliasTarget::Pid(_)) | None => None,
        };
        self.remove_channel_monitor_target(alias, target);
    }

    fn remove_channel_monitor_target(&mut self, alias: &ErlRef, target: Option<ErlPid>) {
        let Some(target) = target else { return };
        let remove_target = self
            .channel_monitors_by_target
            .get_mut(&target)
            .is_some_and(|aliases| {
                aliases.remove(alias);
                aliases.is_empty()
            });
        if remove_target {
            self.channel_monitors_by_target.remove(&target);
        }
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

    #[test]
    fn monitored_channel_reply_removes_monitor_index() {
        let mut reg = AliasRegistry::default();
        let alias = alias_ref(7);
        let target = pid(30);
        reg.insert_monitored_channel(
            alias.clone(),
            target.clone(),
            CompletionSender::new_monitored(|_| {}),
        );

        reg.take_channel(&alias)
            .expect("reply wins")
            .send(Term::from(1));

        assert!(reg.channel_monitors_by_target.is_empty());
        assert!(reg.take_channel_monitors(&target).is_empty());
    }

    #[test]
    fn monitored_channel_target_exit_wins_once_with_exact_reason() {
        let sink: Arc<Mutex<Vec<Result<dreamvm_term::OffHeapTerm, dreamvm_term::OffHeapTerm>>>> =
            Arc::new(Mutex::new(Vec::new()));
        let mut reg = AliasRegistry::default();
        let alias = alias_ref(8);
        let target = pid(31);
        let sink_w = Arc::clone(&sink);
        reg.insert_monitored_channel(
            alias.clone(),
            target.clone(),
            CompletionSender::new_monitored(move |result| {
                sink_w.lock().expect("sink lock").push(result)
            }),
        );

        let mut senders = reg.take_channel_monitors(&target);
        assert_eq!(senders.len(), 1);
        senders
            .pop()
            .expect("one monitor")
            .server_down(Term::atom(erly_symbols::Atom::known("boom")));

        let results = sink.lock().expect("sink lock");
        assert_eq!(results.len(), 1);
        assert!(results[0].is_err());
        assert!(reg.take_channel(&alias).is_none(), "late reply is dropped");
        assert!(reg.take_channel_monitors(&target).is_empty());
        assert!(reg.channel_monitors_by_target.is_empty());
    }

    #[test]
    fn replacing_monitored_channel_removes_old_target_index() {
        let mut reg = AliasRegistry::default();
        let alias = alias_ref(9);
        let old_target = pid(32);
        reg.insert_monitored_channel(
            alias.clone(),
            old_target.clone(),
            CompletionSender::new_monitored(|_| {}),
        );

        reg.insert(alias.clone(), pid(33));

        assert!(reg.take_channel_monitors(&old_target).is_empty());
        assert_eq!(reg.get(&alias), Some(pid(33)));
        assert!(reg.channel_monitors_by_target.is_empty());
    }
}
