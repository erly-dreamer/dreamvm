//! VM-wide process aliases and native completion aliases.
//!
//! A BEAM process alias is a reference that resolves to one owning process
//! regardless of which scheduler handles the send. Sibling
//! [`crate::ProcessTable`] values therefore share one [`AliasRegistry`]; an alias
//! cannot be resolved correctly by consulting only the receiver table's local
//! process records.
//!
//! Most aliases target a [`dreamvm_term::Pid`] and follow BEAM's `erlang:alias/0,1` and
//! `[alias|Ref]` semantics. The native boundary also uses one-shot channel
//! aliases to route an off-VM `call` or `eval` reply. Resolving a channel alias
//! consumes it and hands an [`OwnedTerm`] to [`CompletionSender`]. Channel
//! aliases are not visible to BEAM code, so they do not change ordinary alias
//! behavior.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, RwLock};

use dreamvm_term::OwnedTerm;

use dreamvm_term::{Pid, Ref, VmIdentityDomain};

/// The shared handle every sibling `ProcessTable` holds. Cloning it is a cheap
/// `Arc::clone`; all clones observe one another's writes under the lock.
pub type SharedAliasRegistry = Arc<RwLock<AliasRegistry>>;

/// One selected off-VM eval terminal.

#[derive(Debug)]
pub enum SelectedEvalCompletion {
    /// The applied MFA returned one canonical owned value.
    Return(OwnedTerm),
    /// The applied MFA raised with its exact class, reason, and stacktrace.
    Raise {
        /// Whether the runner raised `error`, `exit`, or `throw`.
        class: dreamvm_error::Class,
        /// Exact canonical exception reason.
        reason: OwnedTerm,
        /// Exact canonical stacktrace.
        stacktrace: OwnedTerm,
    },
    /// The scheduler could not retain enough bounded construction capacity to
    /// publish the result.
    SystemLimit,
}

enum SelectedCompletionRoute {
    Message(Box<dyn FnOnce(Result<OwnedTerm, OwnedTerm>) + Send + Sync>),
    Eval(Box<dyn FnOnce(SelectedEvalCompletion) + Send + Sync>),
}

/// Create a fresh, empty shared alias registry.
///
/// `ProcessTable::new` / `with_arc_pid_gen` each call this for a standalone
/// table; `Scheduler::new_sibling` instead clones the primary's handle so all
/// N tables share one node-global alias table.
pub fn new_shared(domain: VmIdentityDomain) -> SharedAliasRegistry {
    Arc::new(RwLock::new(AliasRegistry::new(domain)))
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
    send: SelectedCompletionRoute,
    /// Local call-monitor bookkeeping. Keeping the target beside its one-shot
    /// route avoids a second alias-keyed map in [`AliasRegistry`].
    monitor_target: Option<Pid>,
}

impl CompletionSender {
    /// Compile-time ownership contract for the opaque one-shot route.
    /// The completion route owns its result until the target consumes it.
    fn assert_opaque_owner_contract(&self) {
        let Self {
            send,
            monitor_target,
        } = self;

        let _: &SelectedCompletionRoute = send;
        let _: &Option<Pid> = monitor_target;
    }

    /// Wrap a selected one-shot destination-owned completion route.
    pub fn new_owned(send: impl FnOnce(OwnedTerm) + Send + Sync + 'static) -> Self {
        Self {
            send: SelectedCompletionRoute::Message(Box::new(move |result| {
                if let Ok(reply) = result {
                    send(reply);
                }
            })),
            monitor_target: None,
        }
    }

    /// Wrap one selected purpose-specific eval completion route.
    pub fn new_eval(send: impl FnOnce(SelectedEvalCompletion) + Send + Sync + 'static) -> Self {
        Self {
            send: SelectedCompletionRoute::Eval(Box::new(send)),
            monitor_target: None,
        }
    }

    /// Wrap a selected monitored completion route with exact owned outcomes.
    pub fn new_monitored_owned(
        send: impl FnOnce(Result<OwnedTerm, OwnedTerm>) + Send + Sync + 'static,
    ) -> Self {
        Self {
            send: SelectedCompletionRoute::Message(Box::new(send)),
            monitor_target: None,
        }
    }

    /// Hand one selected owned reply to the destination route.
    pub fn send_owned(self, term: OwnedTerm) {
        match self.send {
            SelectedCompletionRoute::Message(send) => send(Ok(term)),
            SelectedCompletionRoute::Eval(send) => {
                send(SelectedEvalCompletion::Return(term));
            }
        }
    }

    /// Publish one selected typed eval terminal.
    pub fn complete_eval(self, completion: SelectedEvalCompletion) {
        match self.send {
            SelectedCompletionRoute::Eval(send) => send(completion),
            SelectedCompletionRoute::Message(send) => match completion {
                SelectedEvalCompletion::Return(value) => send(Ok(value)),
                SelectedEvalCompletion::Raise {
                    reason, stacktrace, ..
                } => {
                    drop(stacktrace);
                    send(Err(reason));
                }
                SelectedEvalCompletion::SystemLimit => drop(send),
            },
        }
    }

    /// Complete a selected monitored route with one exact owned reason.
    pub fn server_down_owned(self, reason: OwnedTerm) {
        match self.send {
            SelectedCompletionRoute::Message(send) => send(Err(reason)),
            SelectedCompletionRoute::Eval(send) => {
                drop(reason);
                drop(send);
            }
        }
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
    Pid(Pid),
    /// One selected process-alias admission reserved its fresh registry seat.
    ///
    /// The owner remains available for exact process-exit cleanup, but the
    /// alias is deliberately invisible to send and priority resolution until
    /// the admission transaction commits. The generation rejects stale commit
    /// and cancellation handles without exposing another alias authority.
    PidReserved {
        /// Nonwrapping claim identity.
        generation: core::num::NonZeroU64,
        /// Process that will own the alias after commit.
        owner: Pid,
    },
    /// The off-VM completion route: the ref resolves to a waiting operation's
    /// channel and a send hands the term to it. Never BEAM-visible.
    Channel(CompletionSender),
    /// One selected send has reserved this channel's sole completion.
    ///
    /// The sender remains in the registry so cancellation or monitored target
    /// exit can still win while ordinary and sequential trace events prepare.
    /// Other sends observe the busy reservation and cannot overtake it.
    ChannelReserved {
        /// Nonwrapping claim identity used to reject stale commit and drop.
        generation: core::num::NonZeroU64,
        /// Exact completion route, present until cancellation or commit.
        sender: Option<CompletionSender>,
    },
}

impl AliasTarget {
    fn assert_root_contract(&self) {
        match self {
            Self::Pid(pid) => {
                let _: &Pid = pid;
            }

            Self::PidReserved { generation, owner } => {
                let _: &core::num::NonZeroU64 = generation;
                let _: &Pid = owner;
            }
            Self::Channel(sender) => {
                let _: &CompletionSender = sender;
            }

            Self::ChannelReserved { generation, sender } => {
                let _: &core::num::NonZeroU64 = generation;
                let _: &Option<CompletionSender> = sender;
            }
        }
        let _: fn(&CompletionSender) = CompletionSender::assert_opaque_owner_contract;
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct AliasRefKey {
    words: [u32; erly_symbols::REF_MAX_IDS],
    len: u8,
}

impl AliasRefKey {
    fn assert_gc_field_contract(&self) {
        let Self { words, len } = self;
        let _: &[u32; erly_symbols::REF_MAX_IDS] = words;
        let _: &u8 = len;
    }

    fn for_domain(alias: &Ref, domain: &VmIdentityDomain) -> Option<Self> {
        alias.local_parts(domain)?;
        Some(Self::from_local(alias))
    }

    fn for_runtime(
        alias: &Ref,
        domain: &VmIdentityDomain,
        owner: &dreamvm_term::VmIdentityRuntimeOwner,
    ) -> Option<Self> {
        alias.local_parts_in_runtime(domain, owner)?;
        Some(Self::from_local(alias))
    }

    fn from_local(alias: &Ref) -> Self {
        let normalized_len = alias
            .ids()
            .iter()
            .rposition(|word| *word != 0)
            .map_or(0, |index| index + 1);
        let mut words = [0; erly_symbols::REF_MAX_IDS];
        words[..normalized_len].copy_from_slice(&alias.ids()[..normalized_len]);
        Self {
            words,
            len: normalized_len as u8,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct AliasPidKey {
    id: u32,
    serial: u32,
}

impl AliasPidKey {
    fn assert_gc_field_contract(&self) {
        let Self { id, serial } = self;
        let _: &u32 = id;
        let _: &u32 = serial;
    }

    fn for_domain(pid: &Pid, domain: &VmIdentityDomain) -> Option<Self> {
        let (id, serial) = pid.local_parts(domain)?;
        Some(Self { id, serial })
    }
}

#[derive(Default)]
struct PriorityAliasOwner {
    live: usize,
    reserved: usize,
}

/// The node-global alias table: exact VM-local alias [`Ref`] -> [`AliasTarget`].
pub struct AliasRegistry {
    domain: VmIdentityDomain,
    alias_to_target: HashMap<AliasRefKey, (Ref, AliasTarget)>,
    /// Exact live and reserved process-alias cohorts. Scalar keys retain no
    /// additional PID, reference or execution-root owner.
    process_aliases_by_owner: HashMap<AliasPidKey, HashSet<AliasRefKey>>,
    /// Monitored off-VM channel routes indexed by target, so process exit can
    /// complete every operation watching that process without scanning
    /// unrelated aliases. The matching forward edge lives on the channel entry
    /// itself; completion and cancellation therefore do not maintain a second
    /// alias-keyed map.
    channel_monitors_by_target: HashMap<AliasPidKey, (Pid, HashSet<AliasRefKey>)>,
    /// The subset of live aliases created as *priority aliases*
    /// (`erlang:alias([priority])`, OTP 28+ / EEP-76). A message sent to one of
    /// these via `erlang:send(Alias, Msg, [priority])` is inserted at the head of
    /// the receiver's mailbox (ahead of ordinary messages, FIFO within the
    /// priority class) rather than at the tail. An ordinary alias is absent from
    /// this set, so priority membership is a pure additive overlay on the
    /// existing target map -- an ordinary alias behaves byte-identically. Only
    /// `Pid` aliases are ever priority aliases (channel aliases are not
    /// BEAM-visible).
    priority_aliases: HashSet<AliasRefKey>,
    /// Original owner query metadata. Reserved credit retains its map seat
    /// across publication, but only live process aliases enable reception.
    priority_owners: HashMap<AliasPidKey, PriorityAliasOwner>,
    /// Process aliases consumed by their first admitted alias message.
    reply_aliases: HashSet<AliasRefKey>,

    next_channel_reservation: core::num::NonZeroU64,

    next_process_reservation: core::num::NonZeroU64,
}

impl AliasRegistry {
    /// Compile-time ownership contract for the shared alias registry.
    pub(crate) fn assert_detached_root_contract(&self) {
        let Self {
            domain,
            alias_to_target,
            process_aliases_by_owner,
            channel_monitors_by_target,
            priority_aliases,
            priority_owners,
            reply_aliases,

            next_channel_reservation,

            next_process_reservation,
        } = self;
        let _: &VmIdentityDomain = domain;
        let _: &HashMap<AliasRefKey, (Ref, AliasTarget)> = alias_to_target;
        let _: &HashMap<AliasPidKey, HashSet<AliasRefKey>> = process_aliases_by_owner;
        let _: &HashMap<AliasPidKey, (Pid, HashSet<AliasRefKey>)> = channel_monitors_by_target;
        let _: &HashSet<AliasRefKey> = priority_aliases;
        let _: &HashMap<AliasPidKey, PriorityAliasOwner> = priority_owners;
        let _: fn(&PriorityAliasOwner) = |owner| {
            let PriorityAliasOwner { live, reserved } = owner;
            let _: &usize = live;
            let _: &usize = reserved;
        };
        let _: &HashSet<AliasRefKey> = reply_aliases;

        let _: &core::num::NonZeroU64 = next_channel_reservation;

        let _: &core::num::NonZeroU64 = next_process_reservation;
        let _: fn(&AliasTarget) = AliasTarget::assert_root_contract;
        let _: fn(&AliasRefKey) = AliasRefKey::assert_gc_field_contract;
        let _: fn(&AliasPidKey) = AliasPidKey::assert_gc_field_contract;
    }

    /// Create an empty alias registry bound to one VM identity domain.
    ///
    /// The binding prevents source-erased local reference and PID fields from
    /// being accepted as authority in another VM.
    pub fn new(domain: VmIdentityDomain) -> Self {
        Self {
            domain,
            alias_to_target: HashMap::new(),
            process_aliases_by_owner: HashMap::new(),
            channel_monitors_by_target: HashMap::new(),
            priority_aliases: HashSet::new(),
            priority_owners: HashMap::new(),
            reply_aliases: HashSet::new(),

            next_channel_reservation: core::num::NonZeroU64::MIN,

            next_process_reservation: core::num::NonZeroU64::MIN,
        }
    }

    fn alias_key(&self, alias: &Ref) -> Option<AliasRefKey> {
        AliasRefKey::for_domain(alias, &self.domain)
    }

    fn alias_key_in_runtime(
        &self,
        alias: &Ref,
        owner: &dreamvm_term::VmIdentityRuntimeOwner,
    ) -> Option<AliasRefKey> {
        AliasRefKey::for_runtime(alias, &self.domain, owner)
    }

    fn pid_key(&self, pid: &Pid) -> Option<AliasPidKey> {
        AliasPidKey::for_domain(pid, &self.domain)
    }

    // Prepare a new owner bucket locally: failed admission may increase
    // capacity, but cannot publish an empty reverse edge or consume an alias.
    fn try_prepare_process_owner(
        &mut self,
        owner: AliasPidKey,
    ) -> Result<Option<HashSet<AliasRefKey>>, std::collections::TryReserveError> {
        if let Some(aliases) = self.process_aliases_by_owner.get_mut(&owner) {
            aliases.try_reserve(1)?;
            Ok(None)
        } else {
            self.process_aliases_by_owner.try_reserve(1)?;
            let mut aliases = HashSet::new();
            aliases.try_reserve(1)?;
            Ok(Some(aliases))
        }
    }

    fn prepare_process_owner(&mut self, owner: AliasPidKey) -> Option<HashSet<AliasRefKey>> {
        if let Some(aliases) = self.process_aliases_by_owner.get_mut(&owner) {
            aliases.reserve(1);
            None
        } else {
            self.process_aliases_by_owner.reserve(1);
            Some(HashSet::with_capacity(1))
        }
    }

    fn remove_process_owner_edge(&mut self, alias: &AliasRefKey, replacement: Option<AliasPidKey>) {
        let owner = match self.alias_to_target.get(alias) {
            Some((_, AliasTarget::Pid(owner) | AliasTarget::PidReserved { owner, .. })) => self
                .pid_key(owner)
                .expect("stored process alias belongs to this VM"),
            _ => return,
        };
        // Keep the already reserved bucket when overwriting within one owner.
        if Some(owner) == replacement {
            return;
        }
        let aliases = self
            .process_aliases_by_owner
            .get_mut(&owner)
            .expect("every process alias retains its reverse owner edge");
        assert!(
            aliases.remove(alias),
            "the reverse owner contains this exact alias"
        );
        if aliases.is_empty() {
            self.process_aliases_by_owner.remove(&owner);
        }
    }

    fn insert_process_owner_edge(
        &mut self,
        alias: AliasRefKey,
        owner: AliasPidKey,
        prepared: Option<HashSet<AliasRefKey>>,
    ) {
        if let Some(aliases) = prepared {
            self.process_aliases_by_owner.insert(owner, aliases);
        }
        self.process_aliases_by_owner
            .get_mut(&owner)
            .expect("process alias admission reserved its owner bucket")
            .insert(alias);
    }

    /// Whether this exact owner has a published priority process alias.
    /// Reserved references and channel routes never contribute live credit.
    #[must_use]
    pub fn has_priority_aliases(&self, owner: &Pid) -> bool {
        self.pid_key(owner)
            .and_then(|key| self.priority_owners.get(&key))
            .is_some_and(|entry| entry.live != 0)
    }

    fn retire_priority_owner(&mut self, alias: &AliasRefKey) {
        if !self.priority_aliases.contains(alias) {
            return;
        }
        let (owner, reserved) = match self.alias_to_target.get(alias) {
            Some((_, AliasTarget::Pid(owner))) => (owner, false),
            Some((_, AliasTarget::PidReserved { owner, .. })) => (owner, true),
            _ => return,
        };
        let key = self
            .pid_key(owner)
            .expect("registered alias has its original owner key");
        let entry = self
            .priority_owners
            .get_mut(&key)
            .expect("a priority process alias retains its original owner credit");
        let count = if reserved {
            &mut entry.reserved
        } else {
            &mut entry.live
        };
        *count = count
            .checked_sub(1)
            .expect("one original priority alias credit");
        if entry.live == 0 && entry.reserved == 0 {
            self.priority_owners.remove(&key);
        }
    }

    // The infallible insertion APIs already admit map storage. Selected
    // reservation publication instead consumes its pre-seated credit below.
    fn add_live_priority_owner(&mut self, alias: &AliasRefKey) {
        if !self.priority_aliases.contains(alias) {
            return;
        }
        let Some((_, AliasTarget::Pid(owner))) = self.alias_to_target.get(alias) else {
            return;
        };
        let key = self
            .pid_key(owner)
            .expect("registered alias has its original owner key");
        let entry = self.priority_owners.entry(key).or_default();
        entry.live = entry
            .live
            .checked_add(1)
            .expect("live credit fits admitted alias storage");
    }

    fn reserve_priority_owner(
        &mut self,
        key: AliasPidKey,
    ) -> Result<(), SelectedProcessAliasReservationRejection> {
        let failure = SelectedProcessAliasReservationRejection::Allocation;
        if let Some(entry) = self.priority_owners.get_mut(&key) {
            entry
                .live
                .checked_add(entry.reserved)
                .and_then(|total| total.checked_add(1))
                .ok_or(failure)?;
            entry.reserved += 1;
        } else {
            self.priority_owners.try_reserve(1).map_err(|_| failure)?;
            self.priority_owners.insert(
                key,
                PriorityAliasOwner {
                    live: 0,
                    reserved: 1,
                },
            );
        }
        Ok(())
    }

    fn publish_process_alias(&mut self, alias: &Ref, generation: core::num::NonZeroU64) -> bool {
        let Some(key) = self.alias_key(alias) else {
            return false;
        };
        let owner = match self.alias_to_target.get(&key) {
            Some((
                _,
                AliasTarget::PidReserved {
                    generation: current,
                    owner,
                },
            )) if *current == generation => owner.clone(),
            _ => return false,
        };
        if self.priority_aliases.contains(&key) {
            let owner_key = self
                .pid_key(&owner)
                .expect("reserved alias has its original owner key");
            let entry = self
                .priority_owners
                .get_mut(&owner_key)
                .expect("original priority reservation retains its owner row");
            entry.reserved = entry
                .reserved
                .checked_sub(1)
                .expect("one original reservation credit");
            // reserve_priority_owner checks live + reserved before the token
            // escapes. Moving its credit to live cannot overflow or allocate.
            entry.live += 1;
        }
        self.alias_to_target
            .get_mut(&key)
            .expect("exact original alias reservation")
            .1 = AliasTarget::Pid(owner);
        true
    }

    /// Record `alias` -> `owner`. A re-insert of the same alias overwrites
    /// (BEAM's `erlang:alias/0` mints a fresh ref each call, so collisions do not
    /// occur in practice; overwrite keeps the op total).
    ///
    /// # Panics
    ///
    /// Panics if `alias` or `owner` carries local parts from a different VM
    /// identity domain than the one this registry is bound to. Every alias
    /// and PID entering the registry is minted by this VM (`erlang:alias/0`,
    /// `self/0`), so a foreign-domain value here indicates a caller bug
    /// upstream, not a reachable runtime condition.
    pub fn insert(&mut self, alias: Ref, owner: Pid) {
        let key = self
            .alias_key(&alias)
            .expect("an alias registry only accepts its VM's local refs");
        let owner_key = self
            .pid_key(&owner)
            .expect("a process alias owner must belong to the registry VM");
        {
            self.alias_to_target.reserve(1);
            let prepared = self.prepare_process_owner(owner_key);
            self.remove_process_owner_edge(&key, Some(owner_key));
            self.remove_channel_monitor(&alias);
            self.insert_process_owner_edge(key.clone(), owner_key, prepared);
        }
        self.retire_priority_owner(&key);
        self.alias_to_target
            .insert(key.clone(), (alias, AliasTarget::Pid(owner)));
        self.add_live_priority_owner(&key);
    }

    /// Record `alias` -> `owner` AND mark it a *priority alias* (EEP-76). Used by
    /// `erlang:alias([priority])`. A subsequent `erlang:send(alias, Msg,
    /// [priority])` inserts the message ahead of ordinary mailbox traffic.
    ///
    /// # Panics
    ///
    /// Panics if `alias` or `owner` carries local parts from a different VM
    /// identity domain than the one this registry is bound to; see
    /// [`insert`](Self::insert) for why that cannot happen through the
    /// normal `erlang:alias([priority])` path.
    pub fn insert_priority(&mut self, alias: Ref, owner: Pid) {
        let key = self
            .alias_key(&alias)
            .expect("an alias registry only accepts its VM's local refs");
        let owner_key = self
            .pid_key(&owner)
            .expect("a process alias owner must belong to the registry VM");
        {
            self.alias_to_target.reserve(1);
            self.priority_aliases.reserve(1);
            let prepared = self.prepare_process_owner(owner_key);
            self.remove_process_owner_edge(&key, Some(owner_key));
            self.remove_channel_monitor(&alias);
            self.insert_process_owner_edge(key.clone(), owner_key, prepared);
        }
        self.retire_priority_owner(&key);
        self.alias_to_target
            .insert(key.clone(), (alias, AliasTarget::Pid(owner)));
        self.priority_aliases.insert(key.clone());
        self.add_live_priority_owner(&key);
    }

    /// Record `alias` -> a channel completion route. Off-VM calls, evals, and
    /// waits use these routes instead of a process mailbox. Never a priority
    /// alias (channel aliases are not BEAM-visible). Replacing a process alias
    /// discards its priority and first-reply options.
    ///
    /// # Panics
    ///
    /// Panics if `alias` carries local parts from a different VM identity
    /// domain than the one this registry is bound to. Channel aliases are
    /// minted by this VM's channel machinery, so a foreign-domain ref here
    /// indicates a caller bug upstream, not a reachable runtime condition.
    pub fn insert_channel(&mut self, alias: Ref, sender: CompletionSender) {
        self.remove_channel_monitor(&alias);
        let key = self
            .alias_key(&alias)
            .expect("a channel alias must belong to the registry VM");
        self.retire_priority_owner(&key);
        self.remove_process_owner_edge(&key, None);
        self.priority_aliases.remove(&key);
        self.reply_aliases.remove(&key);
        self.alias_to_target
            .insert(key, (alias, AliasTarget::Channel(sender)));
    }

    /// Fallibly admit one selected channel alias before external visibility.
    pub(crate) fn try_insert_channel(
        &mut self,
        alias: Ref,
        sender: CompletionSender,
    ) -> Result<(), CompletionSender> {
        let Some(key) = self.alias_key(&alias) else {
            return Err(sender);
        };
        if self.alias_to_target.contains_key(&key) || self.alias_to_target.try_reserve(1).is_err() {
            return Err(sender);
        }
        self.alias_to_target
            .insert(key, (alias, AliasTarget::Channel(sender)));
        Ok(())
    }

    /// Record a channel alias and bind its terminal lifetime to `target`.
    /// Completion, cancellation, and target exit all consume the same alias
    /// entry, so exactly one outcome wins. Replacing a process alias discards
    /// its priority and first-reply options.
    ///
    /// # Panics
    ///
    /// Panics if `alias` or `target` carries local parts from a different VM
    /// identity domain than the one this registry is bound to; see
    /// [`insert`](Self::insert) for why that cannot happen through the
    /// normal channel-monitoring path.
    pub fn insert_monitored_channel(
        &mut self,
        alias: Ref,
        target: Pid,
        mut sender: CompletionSender,
    ) {
        self.remove_channel_monitor(&alias);
        let alias_key = self
            .alias_key(&alias)
            .expect("a channel alias must belong to the registry VM");
        let target_key = self
            .pid_key(&target)
            .expect("a monitored channel target must belong to the registry VM");
        self.remove_process_owner_edge(&alias_key, None);
        self.retire_priority_owner(&alias_key);
        self.priority_aliases.remove(&alias_key);
        self.reply_aliases.remove(&alias_key);
        sender.monitor_target = Some(target.clone());
        self.alias_to_target
            .insert(alias_key.clone(), (alias, AliasTarget::Channel(sender)));
        self.channel_monitors_by_target
            .entry(target_key)
            .or_insert_with(|| (target, HashSet::new()))
            .1
            .insert(alias_key);
    }

    /// Fallibly admit one selected monitored channel alias.
    ///
    /// Every map and set seat is reserved before either the alias or reverse
    /// monitor index becomes visible. The caller holds the registry write lock,
    /// so no sibling scheduler can consume those seats between admission and
    /// the infallible inserts.
    pub(crate) fn try_insert_monitored_channel(
        &mut self,
        alias: Ref,
        target: Pid,
        mut sender: CompletionSender,
    ) -> Result<(), CompletionSender> {
        let Some(alias_key) = self.alias_key(&alias) else {
            return Err(sender);
        };
        let Some(target_key) = self.pid_key(&target) else {
            return Err(sender);
        };
        if self.alias_to_target.contains_key(&alias_key)
            || self.alias_to_target.try_reserve(1).is_err()
        {
            return Err(sender);
        }
        match self.channel_monitors_by_target.get_mut(&target_key) {
            Some((_stored_target, aliases)) => {
                if aliases.try_reserve(1).is_err() {
                    return Err(sender);
                }
            }
            None => {
                if self.channel_monitors_by_target.try_reserve(1).is_err() {
                    return Err(sender);
                }
                let mut aliases = HashSet::new();
                if aliases.try_reserve(1).is_err() {
                    return Err(sender);
                }
                self.channel_monitors_by_target
                    .insert(target_key, (target.clone(), aliases));
            }
        }
        sender.monitor_target = Some(target.clone());
        self.alias_to_target
            .insert(alias_key.clone(), (alias, AliasTarget::Channel(sender)));
        self.channel_monitors_by_target
            .get_mut(&target_key)
            .expect("one admitted monitored target retains its reverse set")
            .1
            .insert(alias_key);
        Ok(())
    }

    /// Whether `alias` is a live priority alias (created with `[priority]`).
    pub fn is_priority(&self, alias: &Ref) -> bool {
        self.alias_key(alias).is_some_and(|key| {
            matches!(
                self.alias_to_target.get(&key),
                Some((_, AliasTarget::Pid(_)))
            ) && self.priority_aliases.contains(&key)
        })
    }

    /// Whether `alias` is a live priority alias under the original runtime owner.
    #[doc(hidden)]
    pub fn is_priority_in_runtime(
        &self,
        alias: &Ref,
        owner: &dreamvm_term::VmIdentityRuntimeOwner,
    ) -> bool {
        self.alias_key_in_runtime(alias, owner).is_some_and(|key| {
            matches!(
                self.alias_to_target.get(&key),
                Some((_, AliasTarget::Pid(_)))
            ) && self.priority_aliases.contains(&key)
        })
    }

    /// Resolve an alias ref to its owner pid, if it is a live *process* alias.
    ///
    /// A channel alias (the off-VM completion route) is never a BEAM-visible pid
    /// target, so pid resolution -- send routing, `is_alive` / demonitor liveness
    /// checks -- skips it and answers `None`.
    pub fn get(&self, alias: &Ref) -> Option<Pid> {
        let key = self.alias_key(alias)?;
        match self.alias_to_target.get(&key) {
            Some((_, AliasTarget::Pid(owner))) => Some(owner.clone()),

            Some((_, AliasTarget::PidReserved { .. })) => None,
            Some((_, AliasTarget::Channel(_))) | None => None,

            Some((_, AliasTarget::ChannelReserved { .. })) => None,
        }
    }

    /// Resolve a process alias while borrowing the original runtime owner.
    #[doc(hidden)]
    pub fn get_in_runtime(
        &self,
        alias: &Ref,
        owner: &dreamvm_term::VmIdentityRuntimeOwner,
    ) -> Option<Pid> {
        let key = self.alias_key_in_runtime(alias, owner)?;
        match self.alias_to_target.get(&key) {
            Some((_, AliasTarget::Pid(owner))) => Some(owner.clone()),
            Some((_, AliasTarget::PidReserved { .. }))
            | Some((_, AliasTarget::Channel(_)))
            | Some((_, AliasTarget::ChannelReserved { .. }))
            | None => None,
        }
    }

    /// Consume a reply alias after its first message installs on its owner.
    /// Explicit aliases remain live. No metadata changes on a refused build.
    #[doc(hidden)]
    pub fn consume_reply(&mut self, alias: &Ref, owner: &Pid) {
        let Some(key) = self.alias_key(alias) else {
            return;
        };
        if self.reply_aliases.contains(&key)
            && matches!(self.alias_to_target.get(&key), Some((_, AliasTarget::Pid(pid))) if pid == owner)
        {
            self.remove(alias);
        }
    }

    /// Resolve one inbound distribution exit to a process alias snapshot.
    ///
    /// Owner and priority qualification come from the same registry read. A
    /// channel alias is not a BEAM process target and therefore resolves as
    /// absent. The wire priority bit is effective only for an active priority
    /// alias, matching the receiver-side EEP-76 gate.
    pub fn selected_inbound_exit_target(
        &self,
        alias: &Ref,
        wire_priority: bool,
    ) -> Option<(Pid, bool)> {
        let key = self.alias_key(alias)?;
        let (_, AliasTarget::Pid(owner)) = self.alias_to_target.get(&key)? else {
            return None;
        };
        Some((
            owner.clone(),
            wire_priority && self.priority_aliases.contains(&key),
        ))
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
    pub fn take_channel(&mut self, alias: &Ref) -> Option<CompletionSender> {
        let key = self.alias_key(alias)?;
        let mut sender = match self.alias_to_target.remove(&key) {
            Some((_stored_alias, AliasTarget::Channel(sender))) => sender,
            Some((stored_alias, target @ AliasTarget::Pid(_))) => {
                // `take_channel` is also a public total operation. Restore a
                // process alias unchanged if a caller asks about the wrong
                // kind of alias.
                self.alias_to_target.insert(key, (stored_alias, target));
                return None;
            }

            Some((stored_alias, target @ AliasTarget::PidReserved { .. })) => {
                self.alias_to_target.insert(key, (stored_alias, target));
                return None;
            }

            Some((stored_alias, target @ AliasTarget::ChannelReserved { .. })) => {
                self.alias_to_target.insert(key, (stored_alias, target));
                return None;
            }
            None => return None,
        };
        self.remove_channel_monitor_target(alias, sender.monitor_target.take());
        Some(sender)
    }

    /// Whether `alias` is currently a live off-VM channel route.
    pub fn contains_channel(&self, alias: &Ref) -> bool {
        match self
            .alias_key(alias)
            .and_then(|key| self.alias_to_target.get(&key))
        {
            Some((_, AliasTarget::Channel(_))) => true,

            Some((_, AliasTarget::ChannelReserved { .. })) => true,
            Some((_, AliasTarget::Pid(_))) | None => false,

            Some((_, AliasTarget::PidReserved { .. })) => false,
        }
    }

    fn reserve_channel(
        &mut self,
        shared: SharedAliasRegistry,
        alias: &Ref,
    ) -> Result<Option<SelectedChannelAliasReservation>, ()> {
        let Some(key) = self.alias_key(alias) else {
            return Ok(None);
        };
        let generation = self.next_channel_reservation;
        let Some(next) = generation.get().checked_add(1) else {
            return Err(());
        };
        let Some((_, target)) = self.alias_to_target.get_mut(&key) else {
            return Ok(None);
        };
        match target {
            AliasTarget::Pid(_) | AliasTarget::PidReserved { .. } => Ok(None),
            AliasTarget::ChannelReserved { .. } => Err(()),
            AliasTarget::Channel(_) => {
                let previous = std::mem::replace(
                    target,
                    AliasTarget::ChannelReserved {
                        generation,
                        sender: None,
                    },
                );
                let AliasTarget::Channel(sender) = previous else {
                    unreachable!("one channel reservation replaces a live channel")
                };
                *target = AliasTarget::ChannelReserved {
                    generation,
                    sender: Some(sender),
                };
                self.next_channel_reservation = core::num::NonZeroU64::new(next)
                    .expect("one incremented channel reservation remains nonzero");
                Ok(Some(SelectedChannelAliasReservation {
                    registry: shared,
                    alias: alias.clone(),
                    generation,
                    active: true,
                }))
            }
        }
    }

    /// Reserve one fresh selected process alias without making it routable.
    fn reserve_process(
        &mut self,
        shared: SharedAliasRegistry,
        alias: Ref,
        owner: Pid,
        priority: bool,
        reply: bool,
    ) -> Result<SelectedProcessAliasReservation, SelectedProcessAliasReservationRejection> {
        let key = self
            .alias_key(&alias)
            .ok_or(SelectedProcessAliasReservationRejection::Domain)?;
        let owner_key = self
            .pid_key(&owner)
            .ok_or(SelectedProcessAliasReservationRejection::Domain)?;
        if self.alias_to_target.contains_key(&key) {
            return Err(SelectedProcessAliasReservationRejection::Occupied);
        }
        let generation = self.next_process_reservation;
        let next = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new)
            .ok_or(SelectedProcessAliasReservationRejection::GenerationExhausted)?;
        self.alias_to_target
            .try_reserve(1)
            .map_err(|_| SelectedProcessAliasReservationRejection::Allocation)?;
        if priority {
            self.priority_aliases
                .try_reserve(1)
                .map_err(|_| SelectedProcessAliasReservationRejection::Allocation)?;
        }
        if reply {
            self.reply_aliases
                .try_reserve(1)
                .map_err(|_| SelectedProcessAliasReservationRejection::Allocation)?;
        }
        let prepared_owner = self
            .try_prepare_process_owner(owner_key)
            .map_err(|_| SelectedProcessAliasReservationRejection::Allocation)?;
        // Reserve credit for the exact marker which publication and removal
        // observe, before the original reservation leaves this registry.
        if priority || self.priority_aliases.contains(&key) {
            self.reserve_priority_owner(owner_key)?;
        }
        if priority {
            self.priority_aliases.insert(key.clone());
        }
        if reply {
            self.reply_aliases.insert(key.clone());
        }
        self.insert_process_owner_edge(key.clone(), owner_key, prepared_owner);
        self.alias_to_target.insert(
            key,
            (
                alias.clone(),
                AliasTarget::PidReserved { generation, owner },
            ),
        );
        self.next_process_reservation = next;
        Ok(SelectedProcessAliasReservation {
            registry: shared,
            alias,
            generation,
            active: true,
        })
    }

    /// Remove a single alias (`erlang:unalias/1` or demonitor-with-flush).
    /// Returns the owner pid it was bound to for a process alias, if present. The
    /// priority-alias flag is cleared with it (a deactivated alias is neither
    /// active nor priority). A channel alias removed here (unalias never targets
    /// one) drops with no pid to report.
    pub fn remove(&mut self, alias: &Ref) -> Option<Pid> {
        let key = self.alias_key(alias)?;
        self.remove_process_owner_edge(&key, None);
        self.retire_priority_owner(&key);
        self.priority_aliases.remove(&key);
        self.reply_aliases.remove(&key);
        self.remove_channel_monitor(alias);
        match self.alias_to_target.remove(&key) {
            Some((_, AliasTarget::Pid(owner))) => Some(owner),

            Some((_, AliasTarget::PidReserved { .. })) => None,
            Some((_, AliasTarget::Channel(_))) | None => None,

            Some((_, AliasTarget::ChannelReserved { .. })) => None,
        }
    }

    /// Drop every *process* alias owned by `owner` (process-exit / halt cleanup).
    /// Retires both live aliases and unpublished process reservations, including
    /// their priority and first-reply options. Channel aliases have no owning
    /// process, so this cleanup leaves them intact (they unregister on reply,
    /// monitored target exit, or when the off-VM caller drops).
    pub fn remove_owned_by(&mut self, owner: &Pid) {
        let Some(owner_key) = self.pid_key(owner) else {
            return;
        };
        if let Some(aliases) = self.process_aliases_by_owner.remove(&owner_key) {
            for alias in aliases {
                self.priority_aliases.remove(&alias);
                self.reply_aliases.remove(&alias);
                self.alias_to_target.remove(&alias);
            }
        }
        self.priority_owners.remove(&owner_key);
    }

    /// Consume every monitored channel alias watching `target`.
    ///
    /// The caller invokes the returned senders after releasing the registry
    /// lock. User-owned wakeups therefore never run while the node-global alias
    /// table is locked.
    pub fn take_channel_monitors(&mut self, target: &Pid) -> Vec<CompletionSender> {
        let mut senders = Vec::with_capacity(self.channel_monitor_count(target));
        self.take_channel_monitors_into(target, &mut senders);
        senders
    }

    pub(crate) fn take_channel_monitors_into(
        &mut self,
        target: &Pid,
        senders: &mut Vec<CompletionSender>,
    ) {
        let Some(target_key) = self.pid_key(target) else {
            return;
        };
        let aliases = self
            .channel_monitors_by_target
            .remove(&target_key)
            .map(|(_, aliases)| aliases)
            .unwrap_or_default();
        for alias in aliases {
            match self.alias_to_target.remove(&alias) {
                Some((_, AliasTarget::Channel(sender))) => senders.push(sender),

                Some((_, AliasTarget::ChannelReserved { sender, .. })) => {
                    if let Some(sender) = sender {
                        senders.push(sender);
                    }
                }
                Some((_, AliasTarget::Pid(_))) | None => {}

                Some((_, AliasTarget::PidReserved { .. })) => {}
            }
        }
    }

    pub(crate) fn take_selected_channel_monitors_into(
        &mut self,
        target: &Pid,
        seats: &mut Vec<crate::table::SelectedClosedCaller>,
    ) {
        let Some(target_key) = self.pid_key(target) else {
            return;
        };
        let aliases = self
            .channel_monitors_by_target
            .remove(&target_key)
            .map(|(_, aliases)| aliases)
            .unwrap_or_default();
        for key in aliases {
            let Some((alias, target)) = self.alias_to_target.remove(&key) else {
                continue;
            };
            let sender = match target {
                AliasTarget::Channel(sender) => Some(sender),
                AliasTarget::ChannelReserved { sender, .. } => sender,
                AliasTarget::Pid(_) | AliasTarget::PidReserved { .. } => None,
            };
            if let Some(sender) = sender {
                seats.push(crate::table::SelectedClosedCaller {
                    alias,
                    sender: Some(sender),
                });
            }
        }
    }

    /// Number of monitored channel aliases watching `target`.
    pub(crate) fn channel_monitor_count(&self, target: &Pid) -> usize {
        let Some(target_key) = self.pid_key(target) else {
            return 0;
        };
        self.channel_monitors_by_target
            .get(&target_key)
            .map_or(0, |(_, aliases)| aliases.len())
    }

    fn remove_channel_monitor(&mut self, alias: &Ref) {
        let Some(key) = self.alias_key(alias) else {
            return;
        };
        let target = match self.alias_to_target.get_mut(&key) {
            Some((_, AliasTarget::Channel(sender))) => sender.monitor_target.take(),
            Some((_, AliasTarget::Pid(_))) | None => None,

            Some((_, AliasTarget::PidReserved { .. })) => None,

            Some((_, AliasTarget::ChannelReserved { sender, .. })) => sender
                .as_mut()
                .and_then(|sender| sender.monitor_target.take()),
        };
        self.remove_channel_monitor_target(alias, target);
    }

    fn remove_channel_monitor_target(&mut self, alias: &Ref, target: Option<Pid>) {
        let Some(target) = target else { return };
        let Some(target_key) = self.pid_key(&target) else {
            return;
        };
        let Some(alias_key) = self.alias_key(alias) else {
            return;
        };
        let remove_target = self
            .channel_monitors_by_target
            .get_mut(&target_key)
            .is_some_and(|(_, aliases)| {
                aliases.remove(&alias_key);
                aliases.is_empty()
            });
        if remove_target {
            self.channel_monitors_by_target.remove(&target_key);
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

/// Move-only claim on one selected off-VM channel alias.
///
/// The claim leaves the completion sender inside the shared registry. This
/// lets cancellation or monitored process exit retire the route while a send
/// prepares trace publications, and prevents a later send from overtaking the
/// claimant. Dropping an unpublished claim restores the live channel.
#[doc(hidden)]
#[must_use = "a selected channel alias reservation must commit or restore"]
pub struct SelectedChannelAliasReservation {
    registry: SharedAliasRegistry,
    alias: Ref,
    generation: core::num::NonZeroU64,
    active: bool,
}

/// Why a fresh selected process-alias reservation was rejected.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedProcessAliasReservationRejection {
    /// Alias or owner belongs to another VM identity domain.
    Domain,
    /// The supposedly fresh alias is already registered.
    Occupied,
    /// The registry could not reserve the placeholder seat.
    Allocation,
    /// The nonwrapping reservation generation was exhausted.
    GenerationExhausted,
}

/// Move-only claim on one invisible selected process alias.
///
/// The placeholder owns the future process owner inside the shared registry,
/// so process exit can remove it before admission commits. A successful commit
/// changes only the existing value in place and therefore cannot allocate.
#[doc(hidden)]
#[must_use = "a selected process alias reservation must commit or cancel"]
pub struct SelectedProcessAliasReservation {
    registry: SharedAliasRegistry,
    alias: Ref,
    generation: core::num::NonZeroU64,
    active: bool,
}

impl SelectedProcessAliasReservation {
    /// Make this exact reserved alias visible to ordinary BEAM sends.
    ///
    /// Returns `false` only when owner-exit cleanup already removed the exact
    /// placeholder. No stale handle can activate a replacement entry.
    #[must_use]
    #[doc(hidden)]
    pub fn commit(mut self) -> bool {
        let committed = {
            let mut registry = self
                .registry
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            registry.publish_process_alias(&self.alias, self.generation)
        };
        self.active = false;
        committed
    }
}

impl Drop for SelectedProcessAliasReservation {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut registry = self
            .registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(key) = registry.alias_key(&self.alias) else {
            return;
        };
        let exact = matches!(
            registry.alias_to_target.get(&key),
            Some((_, AliasTarget::PidReserved { generation, .. }))
                if *generation == self.generation
        );
        if exact {
            registry.remove(&self.alias);
        }
    }
}

impl SelectedChannelAliasReservation {
    /// Borrow the original alias whose completion route is reserved.
    #[must_use]
    #[doc(hidden)]
    pub fn alias(&self) -> &Ref {
        &self.alias
    }

    /// Consume the exact reservation and unregister its completion route.
    ///
    /// `None` means cancellation or target exit won while trace publication
    /// was pending. The caller silently retires the undelivered payload.
    #[must_use]
    #[doc(hidden)]
    pub fn commit(mut self) -> Option<CompletionSender> {
        let sender = {
            let mut registry = self
                .registry
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let key = registry.alias_key(&self.alias)?;
            let exact = matches!(
                registry.alias_to_target.get(&key),
                Some((_, AliasTarget::ChannelReserved { generation, .. }))
                    if *generation == self.generation
            );
            if !exact {
                self.active = false;
                return None;
            }
            let Some((_stored_alias, AliasTarget::ChannelReserved { mut sender, .. })) =
                registry.alias_to_target.remove(&key)
            else {
                unreachable!("an exact channel reservation retains its route")
            };
            let sender = sender
                .take()
                .expect("an exact channel reservation retains one completion sender");
            registry.remove_channel_monitor_target(&self.alias, sender.monitor_target.clone());
            sender
        };
        self.active = false;
        Some(sender)
    }
}

impl Drop for SelectedChannelAliasReservation {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut registry = self
            .registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(key) = registry.alias_key(&self.alias) else {
            return;
        };
        let Some((_, target)) = registry.alias_to_target.get_mut(&key) else {
            return;
        };
        let exact = matches!(
            target,
            AliasTarget::ChannelReserved { generation, .. }
                if *generation == self.generation
        );
        if !exact {
            return;
        }
        let previous = std::mem::replace(
            target,
            AliasTarget::ChannelReserved {
                generation: self.generation,
                sender: None,
            },
        );
        let AliasTarget::ChannelReserved { mut sender, .. } = previous else {
            unreachable!("one dropped reservation restores its exact channel")
        };
        *target = AliasTarget::Channel(
            sender
                .take()
                .expect("one active reservation retains its completion sender"),
        );
    }
}

/// Reserve one local channel alias without consuming its completion route.
///
/// `Ok(None)` means the alias is absent or is a process alias. `Err(())`
/// means another send owns the route or the nonwrapping generation exhausted.
#[doc(hidden)]
#[allow(
    clippy::result_unit_err,
    reason = "the existing reservation protocol exposes an opaque refusal without another owner"
)]
pub fn reserve_selected_channel_alias(
    registry: &SharedAliasRegistry,
    alias: &Ref,
) -> Result<Option<SelectedChannelAliasReservation>, ()> {
    registry
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .reserve_channel(Arc::clone(registry), alias)
}

/// Reserve one fresh local process alias without exposing it to sends.
#[doc(hidden)]
pub fn reserve_selected_process_alias(
    registry: &SharedAliasRegistry,
    alias: Ref,
    owner: Pid,
) -> Result<SelectedProcessAliasReservation, SelectedProcessAliasReservationRejection> {
    registry
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .reserve_process(Arc::clone(registry), alias, owner, false, false)
}

/// Reserve all seats for a process alias with validated delivery options.
#[doc(hidden)]
pub fn reserve_selected_process_alias_options(
    registry: &SharedAliasRegistry,
    alias: Ref,
    owner: Pid,
    priority: bool,
    reply: bool,
) -> Result<SelectedProcessAliasReservation, SelectedProcessAliasReservationRejection> {
    registry
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .reserve_process(Arc::clone(registry), alias, owner, priority, reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn pid(domain: &VmIdentityDomain, id: u32) -> Pid {
        domain.mint_pid(id, 0).expect("valid local test pid")
    }

    fn alias_ref(domain: &VmIdentityDomain, n: u32) -> Ref {
        domain.mint_ref([n, 0, 0]).expect("valid local test ref")
    }

    #[test]
    fn runtime_alias_lookup_preserves_exact_local_provenance() {
        let domain = VmIdentityDomain::new();
        let runtime_owner = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
        let foreign_domain = VmIdentityDomain::new();
        let foreign_owner = dreamvm_term::VmIdentityRuntimeOwner::new(foreign_domain.clone());
        let alias = alias_ref(&domain, 31);
        let external_alias = Ref::external(alias.to_erly());
        let foreign_alias = alias_ref(&foreign_domain, 31);
        let target = pid(&domain, 41);
        let mut registry = AliasRegistry::new(domain.clone());
        registry.insert_priority(alias.clone(), target.clone());
        registry.insert(alias.clone(), target.clone());

        assert_eq!(
            registry.get_in_runtime(&alias, &runtime_owner),
            Some(target)
        );
        assert!(registry.is_priority_in_runtime(&alias, &runtime_owner));
        assert_eq!(registry.get_in_runtime(&alias, &foreign_owner), None);
        assert!(!registry.is_priority_in_runtime(&alias, &foreign_owner));
        assert_eq!(
            registry.get_in_runtime(&foreign_alias, &runtime_owner),
            None
        );
        assert!(!registry.is_priority_in_runtime(&foreign_alias, &runtime_owner));
        assert_eq!(
            registry.get_in_runtime(&external_alias, &runtime_owner),
            None
        );
        assert!(!registry.is_priority_in_runtime(&external_alias, &runtime_owner));
    }

    fn assert_process_owner_index(registry: &AliasRegistry) {
        let mut expected: HashMap<AliasPidKey, HashSet<AliasRefKey>> = HashMap::new();
        for (alias, (_, target)) in &registry.alias_to_target {
            if let AliasTarget::Pid(owner) | AliasTarget::PidReserved { owner, .. } = target {
                expected
                    .entry(registry.pid_key(owner).unwrap())
                    .or_default()
                    .insert(alias.clone());
            }
        }
        assert_eq!(registry.process_aliases_by_owner, expected);
        for alias in registry
            .priority_aliases
            .iter()
            .chain(&registry.reply_aliases)
        {
            assert!(matches!(
                registry.alias_to_target.get(alias),
                Some((_, AliasTarget::Pid(_) | AliasTarget::PidReserved { .. }))
            ));
        }
    }

    #[test]
    fn process_owner_cohorts_follow_overwrite_reply_exit_and_stale_reservations() {
        let domain = VmIdentityDomain::new();
        let registry = new_shared(domain.clone());
        let first = pid(&domain, 61);
        let second = pid(&domain, 62);
        let alias = alias_ref(&domain, 76);
        let unrelated = alias_ref(&domain, 77);
        let channel = alias_ref(&domain, 78);
        {
            let mut aliases = registry.write().unwrap();
            aliases.insert_priority(alias.clone(), first.clone());
            aliases.insert(alias.clone(), first.clone());
            assert_process_owner_index(&aliases);
            aliases.insert(alias.clone(), second.clone());
            aliases.insert(unrelated.clone(), first.clone());
            aliases.insert_monitored_channel(
                channel.clone(),
                second.clone(),
                CompletionSender::new_owned(drop),
            );
            assert_process_owner_index(&aliases);
            aliases.remove_owned_by(&first);
            assert_eq!(aliases.get(&unrelated), None);
            assert_eq!(aliases.get(&alias), Some(second.clone()));
            assert!(aliases.is_priority(&alias));
            assert!(aliases.take_channel(&alias).is_none());
            assert_process_owner_index(&aliases);
            aliases.insert_channel(alias.clone(), CompletionSender::new_owned(drop));
            assert_process_owner_index(&aliases);
            aliases.insert(alias.clone(), first.clone());
            assert!(!aliases.is_priority(&alias));
            assert_eq!(aliases.remove(&alias), Some(first.clone()));
            assert_process_owner_index(&aliases);
        }
        let stale = reserve_selected_process_alias_options(
            &registry,
            alias.clone(),
            first.clone(),
            true,
            true,
        )
        .unwrap();
        {
            let mut aliases = registry.write().unwrap();
            assert_process_owner_index(&aliases);
            aliases.remove_owned_by(&first);
        }
        let replacement = reserve_selected_process_alias_options(
            &registry,
            alias.clone(),
            second.clone(),
            true,
            true,
        )
        .unwrap();
        drop(stale);
        assert_process_owner_index(&registry.read().unwrap());
        assert!(
            replacement.commit(),
            "stale rollback cannot consume the new owner cohort"
        );
        {
            let mut aliases = registry.write().unwrap();
            aliases.consume_reply(&alias, &first);
            assert_eq!(aliases.get(&alias), Some(second.clone()));
            aliases.consume_reply(&alias, &second);
            assert_eq!(aliases.get(&alias), None);
            assert_process_owner_index(&aliases);
            assert_eq!(
                aliases.take_channel_monitors(&second).len(),
                1,
                "process cohorts never consume the separate channel-monitor cohort"
            );
            assert!(aliases.is_empty());
        }
        let reservation =
            reserve_selected_process_alias(&registry, alias.clone(), second.clone()).unwrap();
        registry.write().unwrap().remove_owned_by(&second);
        assert!(
            !reservation.commit(),
            "owner exit beats an unpublished alias commit"
        );
        assert_process_owner_index(&registry.read().unwrap());
    }

    #[test]
    fn process_owner_cohorts_do_not_publish_rejected_admissions() {
        let domain = VmIdentityDomain::new();
        let registry = new_shared(domain.clone());
        let alias = alias_ref(&domain, 79);
        let owner = pid(&domain, 63);
        let reservation = reserve_selected_process_alias_options(
            &registry,
            alias.clone(),
            owner.clone(),
            true,
            true,
        )
        .unwrap();
        assert!(matches!(
            reserve_selected_process_alias(&registry, alias.clone(), owner.clone()),
            Err(SelectedProcessAliasReservationRejection::Occupied)
        ));
        let foreign = VmIdentityDomain::new();
        assert!(matches!(
            reserve_selected_process_alias(&registry, alias_ref(&foreign, 80), owner.clone()),
            Err(SelectedProcessAliasReservationRejection::Domain)
        ));
        assert!(matches!(
            reserve_selected_process_alias(&registry, alias_ref(&domain, 80), pid(&foreign, 63)),
            Err(SelectedProcessAliasReservationRejection::Domain)
        ));
        {
            let mut aliases = registry.write().unwrap();
            aliases.next_process_reservation = core::num::NonZeroU64::new(u64::MAX).unwrap();
            assert_process_owner_index(&aliases);
        }
        assert!(matches!(
            reserve_selected_process_alias(&registry, alias_ref(&domain, 80), owner),
            Err(SelectedProcessAliasReservationRejection::GenerationExhausted)
        ));
        assert_process_owner_index(&registry.read().unwrap());
        drop(reservation);
        let aliases = registry.read().unwrap();
        assert!(aliases.is_empty());
        assert_process_owner_index(&aliases);
    }

    #[test]
    fn priority_owner_credit_follows_reserved_live_and_exit_lifetimes() {
        let domain = VmIdentityDomain::new();
        let owner = pid(&domain, 220);
        let other = pid(&domain, 221);
        let first = alias_ref(&domain, 220);
        let second = alias_ref(&domain, 221);
        let third = alias_ref(&domain, 222);
        let registry = new_shared(domain);
        let reserve = |alias: Ref| {
            reserve_selected_process_alias_options(&registry, alias, owner.clone(), true, false)
                .unwrap()
        };
        let first_pending = reserve(first.clone());
        let second_pending = reserve(second.clone());
        assert!(!registry.read().unwrap().has_priority_aliases(&owner));
        assert!(first_pending.commit());
        assert!(registry.read().unwrap().has_priority_aliases(&owner));
        assert!(!registry.read().unwrap().has_priority_aliases(&other));
        registry.write().unwrap().remove(&first);
        assert!(!registry.read().unwrap().has_priority_aliases(&owner));
        // Removing the last published alias cannot withdraw the other original
        // reservation's owner seat. Its later publication needs no new seat.
        assert!(second_pending.commit());
        assert!(registry.read().unwrap().has_priority_aliases(&owner));
        let third_pending = reserve(third.clone());
        registry.write().unwrap().remove_owned_by(&owner);
        assert!(!registry.read().unwrap().has_priority_aliases(&owner));
        assert!(!third_pending.commit());
        assert!(registry.read().unwrap().is_empty());
        assert!(registry.read().unwrap().priority_owners.is_empty());

        let cancelled = reserve(first);
        drop(cancelled);
        assert!(!registry.read().unwrap().has_priority_aliases(&owner));
        assert!(registry.read().unwrap().priority_owners.is_empty());
    }

    #[test]
    fn priority_owner_credit_after_channel_reuse_follows_new_options() {
        for (publish, priority) in [(false, false), (true, false), (false, true), (true, true)] {
            let domain = VmIdentityDomain::new();
            let first = pid(&domain, 240);
            let second = pid(&domain, 241);
            let alias = alias_ref(&domain, 240);
            let registry = new_shared(domain);
            {
                let mut aliases = registry.write().unwrap();
                aliases.insert_priority(alias.clone(), first.clone());
                aliases.insert_channel(alias.clone(), CompletionSender::new_owned(drop));
                assert!(!aliases.has_priority_aliases(&first));
                assert!(
                    !aliases
                        .priority_aliases
                        .contains(&aliases.alias_key(&alias).unwrap())
                );
                assert!(aliases.take_channel(&alias).is_some());
                assert!(!aliases.is_priority(&alias));
                assert!(aliases.priority_owners.is_empty());
            }
            let reservation = reserve_selected_process_alias_options(
                &registry,
                alias.clone(),
                second.clone(),
                priority,
                false,
            )
            .unwrap();
            assert!(!registry.read().unwrap().has_priority_aliases(&second));
            if publish {
                assert!(reservation.commit());
                let mut aliases = registry.write().unwrap();
                // Channel overwrite discards the old process options. The new
                // process reservation supplies its own priority and owner credit.
                assert_eq!(aliases.get(&alias), Some(second.clone()));
                assert_eq!(aliases.is_priority(&alias), priority);
                assert_eq!(aliases.has_priority_aliases(&second), priority);
                aliases.remove(&alias);
            } else {
                drop(reservation);
            }
            let aliases = registry.read().unwrap();
            assert!(!aliases.has_priority_aliases(&first));
            assert!(!aliases.has_priority_aliases(&second));
            assert!(aliases.priority_owners.is_empty());
            assert!(aliases.is_empty());
        }
    }

    #[test]
    fn priority_owner_overwrite_preserves_target_and_stale_token_semantics() {
        let domain = VmIdentityDomain::new();
        let first = pid(&domain, 230);
        let second = pid(&domain, 231);
        let alias = alias_ref(&domain, 230);
        let registry = new_shared(domain);
        let stale = reserve_selected_process_alias_options(
            &registry,
            alias.clone(),
            first.clone(),
            true,
            false,
        )
        .unwrap();
        {
            let mut aliases = registry.write().unwrap();
            assert!(!aliases.has_priority_aliases(&first));
            // The total insertion API preserves an existing priority marker
            // while replacing the target, including a reserved target.
            aliases.insert(alias.clone(), second.clone());
            assert!(!aliases.has_priority_aliases(&first));
            assert!(aliases.has_priority_aliases(&second));
            assert!(aliases.take_channel(&alias).is_none());
            assert!(aliases.has_priority_aliases(&second));
        }
        assert!(!stale.commit());
        {
            let mut aliases = registry.write().unwrap();
            assert!(aliases.has_priority_aliases(&second));
            aliases.insert_channel(alias.clone(), CompletionSender::new_owned(drop));
            assert!(!aliases.has_priority_aliases(&second));
            assert!(aliases.take_channel(&alias).is_some());
            assert!(aliases.priority_owners.is_empty());
            aliases.insert_priority(alias.clone(), first.clone());
            aliases.insert(alias.clone(), second.clone());
            assert!(!aliases.has_priority_aliases(&first));
            assert!(aliases.has_priority_aliases(&second));
            aliases.remove(&alias);
            assert!(aliases.priority_owners.is_empty());
        }
        let cancelled = reserve_selected_process_alias_options(
            &registry,
            alias.clone(),
            first.clone(),
            true,
            false,
        )
        .unwrap();
        registry
            .write()
            .unwrap()
            .insert_priority(alias.clone(), second.clone());
        drop(cancelled);
        let aliases = registry.read().unwrap();
        assert!(aliases.has_priority_aliases(&second));
        assert!(!aliases.has_priority_aliases(&first));
        assert_eq!(aliases.get(&alias), Some(second));
    }

    #[test]
    fn selected_reply_alias_admission_cancellation_and_first_message() {
        let domain = VmIdentityDomain::new();
        let registry = Arc::new(RwLock::new(AliasRegistry::new(domain.clone())));
        let owner = pid(&domain, 53);
        let alias = alias_ref(&domain, 71);
        let reservation = reserve_selected_process_alias_options(
            &registry,
            alias.clone(),
            owner.clone(),
            true,
            true,
        )
        .expect("fresh alias seats admit");
        {
            let aliases = registry.read().unwrap();
            assert_eq!(aliases.get(&alias), None);
            assert!(!aliases.is_priority(&alias));
            assert!(!aliases.has_priority_aliases(&owner));
        }
        drop(reservation);
        assert!(registry.read().unwrap().is_empty());
        let reservation = reserve_selected_process_alias_options(
            &registry,
            alias.clone(),
            owner.clone(),
            true,
            true,
        )
        .expect("cancelled seats release");
        assert!(reservation.commit());
        {
            let mut aliases = registry.write().unwrap();
            assert_eq!(aliases.get(&alias), Some(owner.clone()));
            assert!(aliases.is_priority(&alias));
            assert!(aliases.has_priority_aliases(&owner));
            aliases.consume_reply(&alias, &pid(&domain, 54));
            assert_eq!(aliases.get(&alias), Some(owner.clone()));
            aliases.consume_reply(&alias, &owner);
            assert_eq!(aliases.get(&alias), None);
            assert!(!aliases.is_priority(&alias));
            assert!(!aliases.has_priority_aliases(&owner));
        }
        let explicit = alias_ref(&domain, 72);
        let reservation = reserve_selected_process_alias_options(
            &registry,
            explicit.clone(),
            owner.clone(),
            false,
            false,
        )
        .unwrap();
        assert!(reservation.commit());
        let mut aliases = registry.write().unwrap();
        aliases.consume_reply(&explicit, &owner);
        assert_eq!(aliases.get(&explicit), Some(owner.clone()));
        aliases.remove_owned_by(&owner);
        assert!(aliases.is_empty());
    }

    #[test]
    fn channel_overwrite_discards_process_options_across_channel_reservation() {
        for monitored in [false, true] {
            for commit_channel in [false, true] {
                let domain = VmIdentityDomain::new();
                let registry = new_shared(domain.clone());
                let alias = alias_ref(&domain, 73);
                let owner = pid(&domain, 55);
                let target = pid(&domain, 56);
                assert!(
                    reserve_selected_process_alias_options(
                        &registry,
                        alias.clone(),
                        owner.clone(),
                        true,
                        true,
                    )
                    .unwrap()
                    .commit()
                );
                {
                    let mut aliases = registry.write().unwrap();
                    if monitored {
                        aliases.insert_monitored_channel(
                            alias.clone(),
                            target.clone(),
                            CompletionSender::new_owned(drop),
                        );
                    } else {
                        aliases.insert_channel(alias.clone(), CompletionSender::new_owned(drop));
                    }
                }
                let reservation = reserve_selected_channel_alias(&registry, &alias)
                    .unwrap()
                    .expect("the replacement is a live channel");
                if commit_channel {
                    drop(reservation.commit().expect("the exact channel commits"));
                } else {
                    drop(reservation);
                }
                let mut aliases = registry.write().unwrap();
                aliases.insert(alias.clone(), owner.clone());
                assert!(
                    !aliases.is_priority(&alias),
                    "channel overwrite clears priority"
                );
                aliases.consume_reply(&alias, &owner);
                assert_eq!(
                    aliases.get(&alias),
                    Some(owner),
                    "channel overwrite clears reply"
                );
                assert!(aliases.take_channel_monitors(&target).is_empty());
            }
        }
    }

    #[test]
    fn channel_overwrite_survives_stale_process_reservation_commit_or_drop() {
        for monitored in [false, true] {
            for commit_process in [false, true] {
                let domain = VmIdentityDomain::new();
                let registry = new_shared(domain.clone());
                let alias = alias_ref(&domain, 74);
                let owner = pid(&domain, 57);
                let target = pid(&domain, 58);
                let reservation = reserve_selected_process_alias_options(
                    &registry,
                    alias.clone(),
                    owner.clone(),
                    true,
                    true,
                )
                .unwrap();
                {
                    let mut aliases = registry.write().unwrap();
                    if monitored {
                        aliases.insert_monitored_channel(
                            alias.clone(),
                            target.clone(),
                            CompletionSender::new_owned(drop),
                        );
                    } else {
                        aliases.insert_channel(alias.clone(), CompletionSender::new_owned(drop));
                    }
                }
                if commit_process {
                    assert!(
                        !reservation.commit(),
                        "a stale process claim cannot replace a channel"
                    );
                } else {
                    drop(reservation);
                }
                let mut aliases = registry.write().unwrap();
                assert!(aliases.contains_channel(&alias));
                aliases.insert(alias.clone(), owner.clone());
                assert!(!aliases.is_priority(&alias));
                aliases.consume_reply(&alias, &owner);
                assert_eq!(aliases.get(&alias), Some(owner));
                assert!(aliases.take_channel_monitors(&target).is_empty());
            }
        }
    }

    #[test]
    fn process_overwrite_retains_options_and_refused_channel_admission() {
        let domain = VmIdentityDomain::new();
        let registry = new_shared(domain.clone());
        let alias = alias_ref(&domain, 75);
        let owner = pid(&domain, 59);
        let replacement = pid(&domain, 60);
        assert!(
            reserve_selected_process_alias_options(&registry, alias.clone(), owner, true, true,)
                .unwrap()
                .commit()
        );
        let mut aliases = registry.write().unwrap();
        assert!(
            aliases
                .try_insert_channel(alias.clone(), CompletionSender::new_owned(drop))
                .is_err()
        );
        assert!(
            aliases
                .try_insert_monitored_channel(
                    alias.clone(),
                    replacement.clone(),
                    CompletionSender::new_owned(drop),
                )
                .is_err()
        );
        aliases.insert(alias.clone(), replacement.clone());
        assert!(aliases.is_priority(&alias));
        aliases.consume_reply(&alias, &replacement);
        assert_eq!(aliases.get(&alias), None);
    }

    /// `take_channel` leaves a live *process* alias untouched. The hot BEAM
    /// send path never disturbs a pid alias through the channel arm.
    #[test]
    fn take_channel_leaves_pid_alias_untouched() {
        let domain = VmIdentityDomain::new();
        let mut reg = AliasRegistry::new(domain.clone());
        let a = alias_ref(&domain, 4);
        reg.insert(a.clone(), pid(&domain, 10));
        assert!(
            reg.take_channel(&a).is_none(),
            "a pid alias is not a channel alias"
        );
        assert_eq!(
            reg.get(&a),
            Some(pid(&domain, 10)),
            "and it stays registered"
        );
    }

    /// An owned channel reply consumes the alias and invokes its sender once.
    #[test]
    fn selected_channel_alias_delivers_owned_reply_once() {
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let domain = VmIdentityDomain::new();
        let mut reg = AliasRegistry::new(domain.clone());
        let alias = alias_ref(&domain, 10);
        let delivered_w = Arc::clone(&delivered);
        reg.insert_channel(
            alias.clone(),
            CompletionSender::new_owned(move |term| {
                delivered_w.lock().expect("sink lock").push(term)
            }),
        );

        reg.take_channel(&alias)
            .expect("first reply resolves")
            .send_owned(OwnedTerm::portable_atom(erly_symbols::Atom::known("reply")));

        let delivered = delivered.lock().expect("sink lock");
        assert_eq!(delivered.len(), 1);
        assert_eq!(
            delivered[0].as_portable_atom(),
            Some(&erly_symbols::Atom::known("reply"))
        );
        assert!(reg.take_channel(&alias).is_none());
    }

    #[test]

    fn selected_monitored_channel_delivers_exact_owned_reason_once() {
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let domain = VmIdentityDomain::new();
        let mut reg = AliasRegistry::new(domain.clone());
        let alias = alias_ref(&domain, 11);
        let target = pid(&domain, 34);
        let delivered_w = Arc::clone(&delivered);
        reg.insert_monitored_channel(
            alias.clone(),
            target.clone(),
            CompletionSender::new_monitored_owned(move |result| {
                delivered_w.lock().expect("sink lock").push(result)
            }),
        );

        let mut senders = reg.take_channel_monitors(&target);
        senders
            .pop()
            .expect("one monitor")
            .server_down_owned(OwnedTerm::portable_atom(erly_symbols::Atom::known("boom")));

        let delivered = delivered.lock().expect("sink lock");
        assert_eq!(delivered.len(), 1);
        assert_eq!(
            delivered[0]
                .as_ref()
                .expect_err("target exit is an error")
                .as_portable_atom(),
            Some(&erly_symbols::Atom::known("boom"))
        );
        assert!(reg.take_channel(&alias).is_none());
        assert!(reg.take_channel_monitors(&target).is_empty());
    }

    #[test]

    fn selected_channel_reservation_blocks_overtake_and_drop_restores() {
        let domain = VmIdentityDomain::new();
        let alias = alias_ref(&domain, 12);
        let registry = new_shared(domain);
        registry
            .write()
            .expect("registry lock")
            .insert_channel(alias.clone(), CompletionSender::new_owned(drop));

        let reservation = reserve_selected_channel_alias(&registry, &alias)
            .expect("first reservation")
            .expect("live channel");
        assert!(
            reserve_selected_channel_alias(&registry, &alias).is_err(),
            "a later sender cannot overtake the exact reservation"
        );
        drop(reservation);
        assert!(
            registry
                .write()
                .expect("registry lock")
                .take_channel(&alias)
                .is_some(),
            "an unpublished reservation restores the channel"
        );
    }

    #[test]

    fn selected_channel_reservation_commit_is_exact_and_one_shot() {
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let delivered_writer = Arc::clone(&delivered);
        let domain = VmIdentityDomain::new();
        let alias = alias_ref(&domain, 13);
        let registry = new_shared(domain);
        registry.write().expect("registry lock").insert_channel(
            alias.clone(),
            CompletionSender::new_owned(move |term| {
                delivered_writer.lock().expect("sink lock").push(term)
            }),
        );

        let reservation = reserve_selected_channel_alias(&registry, &alias)
            .expect("reservation capacity")
            .expect("live channel");
        reservation
            .commit()
            .expect("exact reservation wins")
            .send_owned(OwnedTerm::portable_atom(erly_symbols::Atom::known("reply")));

        assert_eq!(delivered.lock().expect("sink lock").len(), 1);
        assert!(
            reserve_selected_channel_alias(&registry, &alias)
                .expect("spent lookup")
                .is_none(),
            "the committed channel is consumed exactly once"
        );
    }

    #[test]

    fn selected_channel_cancellation_beats_unpublished_reservation() {
        let domain = VmIdentityDomain::new();
        let alias = alias_ref(&domain, 14);
        let registry = new_shared(domain);
        registry
            .write()
            .expect("registry lock")
            .insert_channel(alias.clone(), CompletionSender::new_owned(drop));
        let reservation = reserve_selected_channel_alias(&registry, &alias)
            .expect("reservation capacity")
            .expect("live channel");

        assert!(
            registry
                .write()
                .expect("registry lock")
                .remove(&alias)
                .is_none()
        );
        assert!(
            reservation.commit().is_none(),
            "cancellation retires the unpublished destination"
        );
    }

    #[test]

    fn selected_process_alias_is_invisible_until_allocation_free_commit() {
        let domain = VmIdentityDomain::new();
        let alias = alias_ref(&domain, 140);
        let owner = pid(&domain, 140);
        let registry = new_shared(domain);
        let reservation = reserve_selected_process_alias(&registry, alias.clone(), owner.clone())
            .expect("fresh process alias reserves");

        let snapshot = registry.read().expect("registry lock");
        assert_eq!(snapshot.get(&alias), None, "reserved alias is not routable");
        assert!(!snapshot.is_priority(&alias));
        drop(snapshot);
        assert!(
            reserve_selected_channel_alias(&registry, &alias)
                .expect("a process reservation is not a busy channel route")
                .is_none(),
            "selected send preflight must treat an unpublished process alias as inactive"
        );

        assert!(reservation.commit(), "the exact reservation commits");
        assert_eq!(
            registry.read().expect("registry lock").get(&alias),
            Some(owner)
        );
    }

    #[test]

    fn selected_process_alias_drop_cancels_only_its_exact_placeholder() {
        let domain = VmIdentityDomain::new();
        let alias = alias_ref(&domain, 141);
        let owner = pid(&domain, 141);
        let registry = new_shared(domain);
        let reservation = reserve_selected_process_alias(&registry, alias.clone(), owner)
            .expect("fresh process alias reserves");
        drop(reservation);

        assert!(registry.read().expect("registry lock").is_empty());
        let domain = registry.read().expect("registry lock").domain.clone();
        let replacement =
            reserve_selected_process_alias(&registry, alias.clone(), pid(&domain, 142))
                .expect("cancelled seat may be reused");
        assert!(replacement.commit());
    }

    #[test]

    fn selected_process_alias_owner_exit_beats_stale_commit() {
        let domain = VmIdentityDomain::new();
        let alias = alias_ref(&domain, 143);
        let owner = pid(&domain, 143);
        let registry = new_shared(domain);
        let reservation = reserve_selected_process_alias(&registry, alias.clone(), owner.clone())
            .expect("fresh process alias reserves");
        registry
            .write()
            .expect("registry lock")
            .remove_owned_by(&owner);

        assert!(!reservation.commit());
        assert_eq!(registry.read().expect("registry lock").get(&alias), None);
    }

    #[test]

    fn selected_inbound_exit_resolves_process_priority_in_one_snapshot() {
        let domain = VmIdentityDomain::new();
        let plain = alias_ref(&domain, 15);
        let priority = alias_ref(&domain, 16);
        let channel = alias_ref(&domain, 17);
        let mut registry = AliasRegistry::new(domain.clone());
        registry.insert(plain.clone(), pid(&domain, 40));
        registry.insert_priority(priority.clone(), pid(&domain, 41));
        registry.insert_channel(channel.clone(), CompletionSender::new_owned(drop));

        assert_eq!(
            registry.selected_inbound_exit_target(&plain, true),
            Some((pid(&domain, 40), false)),
            "wire priority cannot promote an ordinary alias"
        );
        assert_eq!(
            registry.selected_inbound_exit_target(&priority, false),
            Some((pid(&domain, 41), false)),
            "an inactive wire priority bit stays ordinary"
        );
        assert_eq!(
            registry.selected_inbound_exit_target(&priority, true),
            Some((pid(&domain, 41), true)),
            "both priority authorities admit priority delivery"
        );
        assert_eq!(
            registry.selected_inbound_exit_target(&channel, true),
            None,
            "an off-VM channel is not a process exit target"
        );
    }
}
