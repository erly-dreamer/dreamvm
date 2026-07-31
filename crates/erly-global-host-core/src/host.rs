//! [`GlobalHost`]: the local `global` name registry, generic over the
//! [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) seam.

use std::collections::HashMap;

use erly_etf::Term;
use erly_node_substrate::{NodeSubstrate, SendTarget, SpawnOptions, SubstrateEvent};
use erly_symbols::{MonitorTarget, Pid, Ref};

use crate::error::GlobalHostError;

/// `GlobalHostError` specialised to a substrate's error.
type SubErr<S> = GlobalHostError<<S as NodeSubstrate>::Error>;

/// One name -> pid registration.
///
/// Mirrors OTP's `global_names` ETS row `{Name, Pid, Method, Ref}`
/// (`global.erl:2229`). `Method` is the cluster-wide conflict resolver, which
/// this local-only crate has no analogue for.
struct Registration {
    /// The registered pid.
    pid: Pid,
    /// The monitor taken on `pid`. Every registration carries one, local or
    /// remote, as OTP's `insert_global_name/6` monitors unconditionally
    /// (`global.erl:2227`).
    monitor: Ref,
}

/// A local `global` name registry, generic over the substrate.
///
/// `GlobalHost` maintains a local name-to-pid registry in the style of OTP's
/// `global` module. It supports `register_name`, `unregister_name`,
/// `whereis_name`, and `send` on the local node. Apart from monitoring, the
/// host queries the substrate only for pid liveness and local/remote routing,
/// so the same logic serves `erly-node-blocking`, `erly-node-tokio`, and a
/// bring-your-own substrate.
///
/// # Monitor-based cleanup
///
/// The host owns a local pid and a mailbox -- either allocated for it by
/// [`with_substrate`](Self::with_substrate) or handed to it by
/// [`with_pid`](Self::with_pid) -- and monitors **every** pid it registers,
/// local or remote, exactly as OTP's `insert_global_name/6` does: its
/// `erlang:monitor(process, Pid, [priority])` is unconditional
/// (`global.erl:2227`), and the very next line records `node(Pid)` for the
/// remote case (`save_node_resource_info/2`, `global.erl:2228`). The caller's
/// drive loop feeds the resulting [`SubstrateEvent::MonitorDown`] back
/// through [`handle_event`](Self::handle_event), which deletes the
/// registration -- OTP's `del_name/2` (`global.erl:1652-1656`,
/// `global.erl:2268-2279`). A process that dies without calling
/// `unregister_name` therefore frees its entry rather than leaving it in the
/// table for the node's lifetime.
///
/// Monitoring a remote pid is a substrate operation, not a host one: the
/// substrate sends `MONITOR_P` to the peer, turns the peer's
/// `MONITOR_P_EXIT` into a `MonitorDown` in this host's mailbox, and
/// synthesises `DOWN … noconnection` itself if the peer disconnects. The
/// host sees one event shape either way, and
/// [`NodeSubstrate::monitor`](erly_node_substrate::NodeSubstrate::monitor)
/// declares pid targets "local or remote" for exactly this reason. Without
/// the remote monitor a remote registration could only ever be removed by an
/// explicit `unregister_name`: the duplicate gate reads a remote pid as
/// permanently alive, so nothing else would release it.
///
/// A driver that never pumps the mailbox still gets OTP's lazy `where/1`
/// semantics on the read path: a dead local pid reads as absent and its name
/// is free for re-registration.
///
/// # Names are arbitrary terms
///
/// OTP `global` names are `term()` -- usually atoms or tuples in practice, but
/// any term is legal (integers, binaries, lists, ...). The registry keys on
/// [`erly_etf::Term`] accordingly. Callers wrapping an atom name write
/// `Term::Atom(name)`.
///
/// # Local-only limitation
///
/// The full OTP `global` protocol maintains a cluster-wide registry via a
/// distributed lock-set protocol. This crate is local-node only:
/// `whereis_name` only returns locally-registered pids; `send` only delivers
/// to locally-registered pids. Remote registrations are not visible.
///
/// # Mailbox type parameter
///
/// `M` is the substrate's mailbox type (`Mailbox` for the blocking node,
/// `AsyncMailbox` for tokio, `()` for a foreign stub). Parameterizing on it
/// -- rather than on the substrate -- keeps the host long-lived while every
/// substrate-touching method stays generic over an `S: NodeSubstrate<Mailbox
/// = M>` acquired transiently at call time (the tokio node hands out a
/// borrow-scoped guard). The bound also pins a host to the runtime whose
/// mailbox receives its DOWNs.
///
/// # OTP reference
///
/// - `global:register_name/2`: `global.erl:399-466`
/// - `global:unregister_name/1`: `global.erl:484-500`
/// - `global:whereis_name/1`: `global.erl:380-383`
/// - `global:send/2`: `global.erl:360-373`
/// - `global:where/1` (liveness): `global.erl:2070-2082`
/// - `insert_global_name/6` (monitor + reverse index): `global.erl:2226-2232`
/// - `del_name/2` (DOWN handler): `global.erl:1652-1656`, `:2268-2279`
pub struct GlobalHost<M> {
    /// The host's own local pid (the `from` in monitor / demonitor calls).
    self_pid: Pid,
    /// The mailbox owned by `self_pid`; `MonitorDown` events arrive here.
    mailbox: M,
    /// The local name registry: name term -> registration.
    registry: HashMap<Term, Registration>,
    /// Reverse index: pid -> the names it holds. Mirrors OTP's `{Pid, Name}`
    /// rows in the `global_pid_names` bag (`global.erl:2230`), which
    /// `check_dupname/2` looks up rather than scanning the whole table
    /// (`global.erl:468-482`).
    pid_to_names: HashMap<Pid, Vec<Term>>,
    /// Reverse index: monitor ref -> the name it guards. Mirrors OTP's
    /// `{Ref, Name}` rows in `global_pid_names` (`global.erl:2231`), which
    /// `del_name/2` looks up to resolve a DOWN to a registration
    /// (`global.erl:2268-2279`).
    ref_to_name: HashMap<Ref, Term>,
    /// When `true`, a pid may hold more than one name (OTP's
    /// `global_multi_name_action = allow`). Default `false` matches OTP's
    /// default of `error`, which rejects duplicate-pid registration.
    allow_multi_name: bool,
}

impl<M> GlobalHost<M> {
    /// Create a new `GlobalHost` with OTP-default duplicate-name behavior
    /// (reject registering one pid under a second name).
    ///
    /// Allocates a local pid for the host and subscribes a mailbox, so the
    /// monitors taken by [`register_name`](Self::register_name) have somewhere
    /// to deliver their `DOWN`. Drain that mailbox in the drive loop and feed
    /// each event to [`handle_event`](Self::handle_event).
    ///
    /// The registry starts empty.
    ///
    /// Generic over any `S: NodeSubstrate<Mailbox = M>`, so the returned host
    /// outlives the (possibly transient) substrate borrow.
    ///
    /// Reach for this constructor when the substrate really can create a
    /// process; [`with_pid`](Self::with_pid) is for a caller that already owns
    /// one.
    ///
    /// # Errors
    ///
    /// Returns [`GlobalHostError::Substrate`] if `spawn_local` fails.
    pub fn with_substrate<S: NodeSubstrate<Mailbox = M>>(
        substrate: &mut S,
    ) -> Result<Self, SubErr<S>> {
        Self::build(substrate, false)
    }

    /// Create a new `GlobalHost` that permits one pid to hold multiple names.
    ///
    /// Mirrors OTP's kernel-wide `global_multi_name_action = allow` escape
    /// hatch (`global.erl:468-482`, `check_dupname`). The OTP default is
    /// `error` (use [`with_substrate`](Self::with_substrate) for that). With
    /// this constructor, `register_name` skips the dup-pid check and a pid may
    /// be registered under any number of distinct names -- each with its own
    /// monitor, as OTP takes one per `insert_global_name/6` call.
    ///
    /// # Errors
    ///
    /// Returns [`GlobalHostError::Substrate`] if `spawn_local` fails.
    ///
    /// Reference: `global.erl:468-482` (`check_dupname`, `{ok, allow}` branch).
    pub fn with_substrate_allowing_multi_name<S: NodeSubstrate<Mailbox = M>>(
        substrate: &mut S,
    ) -> Result<Self, SubErr<S>> {
        Self::build(substrate, true)
    }

    /// Create a `GlobalHost` around a **pre-minted** self pid + mailbox,
    /// rather than spawning one via the substrate.
    ///
    /// The counterpart of [`with_substrate`](Self::with_substrate) for a
    /// caller whose registry process is created outside the substrate and
    /// whose mailbox is driven by the caller's own runtime -- for example,
    /// when the host runs inside a real scheduled process with a driven
    /// mailbox and `NodeSubstrate::spawn_local` only mints a bare pid with no
    /// process-table slot. The monitors this host installs are established
    /// from `self_pid` ([`register_name`](Self::register_name) calls
    /// `substrate.monitor(self_pid, ...)`), so `self_pid` must be the pid
    /// whose mailbox actually receives the resulting `MonitorDown` signals:
    /// the caller's own process pid, not a substrate-minted placeholder. A
    /// phantom pid compiles and registers fine, and then no `DOWN` ever
    /// arrives, so [`handle_event`](Self::handle_event) never fires and dead
    /// registrations accumulate -- only the read-side `where/1` gate on
    /// [`whereis_name`](Self::whereis_name) still holds.
    ///
    /// `mailbox` is the associated `NodeSubstrate::Mailbox`; a caller that
    /// drives its mailbox out-of-band (not through
    /// [`mailbox`](Self::mailbox)) passes its placeholder mailbox type. The
    /// host needs no `trap_exit` flag on `self_pid`: it consumes only
    /// `MonitorDown`, which is delivered regardless -- which is why
    /// `with_substrate` spawns with `trap_exit: false`.
    ///
    /// The registry starts empty, with OTP-default duplicate-name behavior;
    /// [`with_pid_allowing_multi_name`](Self::with_pid_allowing_multi_name) is
    /// the `global_multi_name_action = allow` counterpart. Infallible: nothing
    /// is allocated from the substrate, so there is no `Substrate` error to
    /// surface.
    pub fn with_pid(self_pid: Pid, mailbox: M) -> Self {
        Self::new(self_pid, mailbox, false)
    }

    /// Create a `GlobalHost` around a pre-minted self pid + mailbox that
    /// permits one pid to hold multiple names.
    ///
    /// [`with_pid`](Self::with_pid) with OTP's kernel-wide
    /// `global_multi_name_action = allow` escape hatch, exactly as
    /// [`with_substrate_allowing_multi_name`](Self::with_substrate_allowing_multi_name)
    /// is to [`with_substrate`](Self::with_substrate). See `with_pid` for what
    /// `self_pid` has to be.
    ///
    /// Reference: `global.erl:468-482` (`check_dupname`, `{ok, allow}` branch).
    pub fn with_pid_allowing_multi_name(self_pid: Pid, mailbox: M) -> Self {
        Self::new(self_pid, mailbox, true)
    }

    fn build<S: NodeSubstrate<Mailbox = M>>(
        substrate: &mut S,
        allow_multi_name: bool,
    ) -> Result<Self, SubErr<S>> {
        let (self_pid, mailbox) = substrate
            .spawn_local(SpawnOptions { trap_exit: false })
            .map_err(GlobalHostError::Substrate)?;
        Ok(Self::new(self_pid, mailbox, allow_multi_name))
    }

    /// The one place the struct is built, so the substrate-spawned and
    /// caller-supplied constructors cannot drift in what they initialise.
    fn new(self_pid: Pid, mailbox: M, allow_multi_name: bool) -> Self {
        GlobalHost {
            self_pid,
            mailbox,
            registry: HashMap::new(),
            pid_to_names: HashMap::new(),
            ref_to_name: HashMap::new(),
            allow_multi_name,
        }
    }

    /// Return the host's own local pid -- the `from` of every monitor it takes.
    pub fn self_pid(&self) -> &Pid {
        &self.self_pid
    }

    /// Return a mutable reference to the host's mailbox handle.
    ///
    /// A real driver reads this to produce [`SubstrateEvent`]s; a stub test
    /// driver feeds synthetic events directly via
    /// [`handle_event`](Self::handle_event).
    pub fn mailbox(&mut self) -> &mut M {
        &mut self.mailbox
    }

    /// Register `name` -> `pid` in the local registry, monitoring the pid.
    ///
    /// Returns `Err(AlreadyRegistered)` if the name is already taken by a
    /// *live* pid. Mirroring OTP `where/1` (`global.erl:2070-2082`), a name
    /// whose registered local pid has died (its mailbox is no longer
    /// subscribed) is treated as free: the new registration overwrites the
    /// stale entry, demonitoring whatever the stale entry held.
    ///
    /// Returns `Err(PidAlreadyRegistered)` if `pid` is already registered
    /// under a different name and this host was built with [`with_substrate`]
    /// or [`with_pid`] (OTP default `global_multi_name_action = error`). A host
    /// built with [`with_substrate_allowing_multi_name`] or
    /// [`with_pid_allowing_multi_name`] skips this check
    /// (`global_multi_name_action = allow`). The check is an O(1) reverse-index
    /// lookup, as OTP's `check_dupname/2` is an `ets:lookup` on
    /// `global_pid_names` rather than a table scan.
    ///
    /// The pid is monitored -- local or remote, as OTP's
    /// `insert_global_name/6` monitors unconditionally (`global.erl:2227`) --
    /// so its exit removes the registration once the driver feeds the `DOWN`
    /// to [`handle_event`](Self::handle_event). For a remote pid the DOWN
    /// also arrives when its node disconnects, carrying `noconnection`.
    ///
    /// Registering an already-dead local pid is not an error, and does not
    /// leave a stale row: the substrate answers a monitor on a dead pid with
    /// an immediate `noproc` DOWN (OTP `bif.c`'s `monitor` BIF), so the
    /// registration is deleted on the driver's next turn through
    /// [`handle_event`](Self::handle_event). Until that turn the read path
    /// already hides it ([`whereis_name`](Self::whereis_name) -> `None`,
    /// [`send`](Self::send) -> `NotRegistered`).
    ///
    /// OTP `global:register_name/2` performs a cluster-wide transaction; this
    /// implementation is local-only.
    ///
    /// [`with_substrate`]: Self::with_substrate
    /// [`with_substrate_allowing_multi_name`]: Self::with_substrate_allowing_multi_name
    /// [`with_pid`]: Self::with_pid
    /// [`with_pid_allowing_multi_name`]: Self::with_pid_allowing_multi_name
    ///
    /// # Errors
    ///
    /// - [`AlreadyRegistered`](GlobalHostError::AlreadyRegistered): the name
    ///   is held by a live pid.
    /// - [`PidAlreadyRegistered`](GlobalHostError::PidAlreadyRegistered): the
    ///   pid already holds a different name and this host rejects multi-name
    ///   registrations.
    /// - [`Substrate`](GlobalHostError::Substrate): the `monitor` call failed.
    ///
    /// Reference: `global.erl:454-466`, `global.erl:468-482`,
    /// `global.erl:2070-2082`, `global.erl:2226-2232`.
    pub fn register_name<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        name: Term,
        pid: Pid,
    ) -> Result<(), SubErr<S>> {
        // OTP `where(Name) =:= undefined` gate: a name registered to a dead
        // local pid is considered free. Liveness is creation-aware
        // (`NodeSubstrate::is_process_alive`); see the rationale on
        // `whereis_name` for why comparing creation (not just node name) is
        // correct within a single Node incarnation.
        if let Some(existing) = self.registry.get(&name)
            && substrate.is_process_alive(&existing.pid)
        {
            return Err(GlobalHostError::AlreadyRegistered {
                name: Box::new(name),
            });
        }
        if !self.allow_multi_name
            && let Some(existing_name) = self.pid_to_names.get(&pid).and_then(|names| names.first())
            && substrate.is_process_alive(&pid)
        {
            return Err(GlobalHostError::PidAlreadyRegistered {
                pid,
                existing_name: Box::new(existing_name.clone()),
            });
        }

        // Overwriting a stale entry releases its monitor first: OTP's
        // `delete_global_name2/4` demonitors before the row goes
        // (`global.erl:2298-2312`).
        self.release(substrate, &name);

        // Monitor unconditionally, local pid or remote, as OTP's
        // `insert_global_name/6` does (`global.erl:2227`). For a remote pid
        // the substrate owns the cross-node half -- MONITOR_P out, the peer's
        // MONITOR_P_EXIT (or a synthesised `noconnection` on disconnect) back
        // in as a `MonitorDown` -- so `handle_event` sees one event shape
        // either way.
        let monitor = substrate
            .monitor(self.self_pid.clone(), MonitorTarget::Pid(pid.clone()))
            .map_err(GlobalHostError::Substrate)?;
        self.ref_to_name.insert(monitor.clone(), name.clone());
        self.pid_to_names
            .entry(pid.clone())
            .or_default()
            .push(name.clone());
        self.registry.insert(name, Registration { pid, monitor });
        debug_assert!(
            self.indexes_mirror_registry(),
            "global registry reverse indexes drifted on register_name"
        );
        Ok(())
    }

    /// Remove the registration for `name`, releasing its monitor.
    ///
    /// Idempotent: a no-op whether or not `name` was registered, matching
    /// OTP `global:unregister_name/1`, which returns `ok` in both the
    /// `undefined` (unknown name) and registered branches
    /// (`global.erl:484-500`). Callers that need to distinguish "was it
    /// registered?" call [`whereis_name`](Self::whereis_name) first.
    ///
    /// The substrate is needed only to drop the monitor taken at registration.
    /// The `demonitor` is best-effort and infallible from the caller's view,
    /// keeping `unregister_name` as total as OTP's: `erlang:demonitor/1`
    /// cannot fail, and a substrate that reports one has already lost the
    /// monitor the call was trying to drop.
    ///
    /// Reference: `global.erl:484-500`, `global.erl:2298-2312`.
    pub fn unregister_name<S: NodeSubstrate<Mailbox = M>>(
        &mut self,
        substrate: &mut S,
        name: &Term,
    ) {
        self.release(substrate, name);
        debug_assert!(
            self.indexes_mirror_registry(),
            "global registry reverse indexes drifted on unregister_name"
        );
    }

    /// Look up the pid registered under `name`, applying a liveness check for
    /// local pids.
    ///
    /// Mirrors OTP `global:where/1` (`global.erl:2070-2082`): local pids
    /// gate on `NodeSubstrate::is_process_alive`; a dead local pid returns
    /// `None` even though the registry still holds the entry. Remote pids are
    /// returned as-is -- liveness of remote pids is the responsibility of the
    /// owning node.
    ///
    /// The gate remains even though every registration is monitored: the
    /// `DOWN` -- an ordinary exit's, or the immediate `noproc` for a pid that
    /// was already dead when it was registered -- only deletes the entry once
    /// the driver pumps it into [`handle_event`](Self::handle_event). Until
    /// that turn the entry looks live, and the read path must filter it.
    ///
    /// Local-vs-remote classification is creation-aware
    /// (`NodeSubstrate::is_local_pid` compares both the node name and the
    /// creation counter), so a pid from a previous incarnation of this node
    /// reads as remote and is returned as-is rather than reported as a dead
    /// local pid. Within a single Node instance every local pid this crate
    /// registers shares that Node's creation, so a stale-incarnation pid
    /// cannot arise through this crate's API.
    ///
    /// A substrate models a live local process as one with a subscribed
    /// mailbox. A pid that was allocated but never subscribed, or whose
    /// mailbox was unsubscribed, reads as not alive.
    ///
    /// Returns `None` if the name is not registered locally.
    ///
    /// Reference: `global.erl:380-383`, `global.erl:2070-2082`.
    pub fn whereis_name<S: NodeSubstrate<Mailbox = M>>(
        &self,
        substrate: &S,
        name: &Term,
    ) -> Option<Pid> {
        let entry = self.registry.get(name)?;
        // OTP global.erl:2070-2082 where/1: local pids gate on liveness;
        // remote pids return as-is.
        if substrate.is_local_pid(&entry.pid) && !substrate.is_process_alive(&entry.pid) {
            return None;
        }
        Some(entry.pid.clone())
    }

    /// Send `message` to the pid registered under `name`, returning that pid.
    ///
    /// The returned pid is the one the message was delivered to, matching OTP
    /// `global:send/2` -- `Pid ! Msg, Pid` (`global.erl:362-373`). Callers that
    /// need the recipient therefore do not re-run `whereis_name` after the
    /// send; a second lookup would open a window in which the name is
    /// unregistered or its holder dies, reporting "unknown recipient" for a
    /// message that was in fact delivered.
    ///
    /// Returns `Err(NotRegistered)` if `name` has no live registered pid --
    /// either the name is absent, or its registered local pid is dead. This
    /// mirrors OTP `global:send/2`, which delegates to `whereis_name/1` (and
    /// through it the `where/1` liveness check) and exits with
    /// `{badarg, {Name, Msg}}` when it returns `undefined`
    /// (`global.erl:360-373`). A typed error is surfaced rather than routing
    /// a message to a dead pid.
    ///
    /// Local-vs-remote routing uses `NodeSubstrate::is_local_pid`, which
    /// checks both the node name atom and the creation counter. See the
    /// rationale on [`whereis_name`](Self::whereis_name).
    ///
    /// OTP `global:send/2` searches the cluster-wide ETS table; this
    /// implementation is local-only.
    ///
    /// # Errors
    ///
    /// - [`NotRegistered`](GlobalHostError::NotRegistered): the name is
    ///   absent or its local pid is dead.
    /// - [`Substrate`](GlobalHostError::Substrate): message delivery failed.
    ///
    /// Reference: `global.erl:360-373`, `global.erl:2070-2082`.
    pub fn send<S: NodeSubstrate<Mailbox = M>>(
        &self,
        substrate: &mut S,
        name: &Term,
        message: Term,
    ) -> Result<Pid, SubErr<S>> {
        // OTP send/2 delegates to whereis_name/1 for the where/1 liveness
        // check: a dead local pid reads as undefined and produces {badarg,...}.
        let pid =
            self.whereis_name(substrate, name)
                .ok_or_else(|| GlobalHostError::NotRegistered {
                    name: Box::new(name.clone()),
                })?;

        let target = if substrate.is_local_pid(&pid) {
            SendTarget::LocalPid(pid.clone())
        } else {
            SendTarget::RemotePid(pid.clone())
        };
        substrate
            .send(target, message)
            .map_err(GlobalHostError::Substrate)?;
        Ok(pid)
    }

    /// Handle one substrate-fed event.
    ///
    /// Only [`SubstrateEvent::MonitorDown`] is meaningful: a monitored
    /// registration holder exited, so its name is released. This is OTP's
    /// `handle_info({'DOWN', MonitorRef, ...})` -> `del_name/2`
    /// (`global.erl:1652-1656`, `global.erl:2268-2279`). A `DOWN` whose ref
    /// belongs to no current registration is ignored, exactly as OTP's
    /// `del_name/2` returns the state unchanged when its `global_pid_names`
    /// lookup finds nothing -- the race is real (an `unregister_name` may
    /// overtake an in-flight `DOWN`).
    ///
    /// All other event types are ignored: the host has no protocol traffic of
    /// its own, since the cluster-wide `global` lock-set protocol is out of
    /// scope for this crate.
    ///
    /// No substrate is taken. Deleting the registration needs none, and the
    /// fired monitor needs no `demonitor`.
    pub fn handle_event(&mut self, event: SubstrateEvent) {
        if let SubstrateEvent::MonitorDown { ref_, .. } = event {
            self.on_monitor_down(&ref_);
        }
    }

    /// Return the number of locally-registered names.
    ///
    /// Counts raw registry entries. A holder's exit removes its entry once
    /// the driver feeds the `DOWN` through
    /// [`handle_event`](Self::handle_event); until then a since-dead entry is
    /// still counted. That includes a pid that was already dead when
    /// registered, whose `noproc` DOWN is queued at registration but not yet
    /// pumped.
    pub fn registered_count(&self) -> usize {
        self.registry.len()
    }

    /// Return all locally-registered names.
    ///
    /// Returns raw registry keys, on the same terms as
    /// [`registered_count`](Self::registered_count). Filter through
    /// [`whereis_name`](Self::whereis_name) for a liveness-checked view.
    pub fn registered_names(&self) -> Vec<Term> {
        self.registry.keys().cloned().collect()
    }

    // -----------------------------------------------------------------------
    // Internals
    // -----------------------------------------------------------------------

    /// Drop the registration for `name` and demonitor its holder.
    ///
    /// A no-op for an unregistered name. Best-effort `demonitor`: the target
    /// may already be gone, which is not an error the caller can act on.
    fn release<S: NodeSubstrate<Mailbox = M>>(&mut self, substrate: &mut S, name: &Term) {
        if let Some(reg) = self.take_registration(name) {
            let _ = substrate.demonitor(self.self_pid.clone(), reg.monitor);
        }
    }

    /// Remove `name`'s registration and both of its reverse-index rows.
    ///
    /// The one place a registration leaves the forward map, so the two
    /// indexes cannot drift by being updated in only some of the removal
    /// paths.
    fn take_registration(&mut self, name: &Term) -> Option<Registration> {
        let reg = self.registry.remove(name)?;
        if let Some(names) = self.pid_to_names.get_mut(&reg.pid) {
            if let Some(idx) = names.iter().position(|held| held == name) {
                names.swap_remove(idx);
            }
            if names.is_empty() {
                self.pid_to_names.remove(&reg.pid);
            }
        }
        self.ref_to_name.remove(&reg.monitor);
        Some(reg)
    }

    /// OTP `del_name/2`: resolve a fired monitor to its name and delete the
    /// registration (`global.erl:2268-2279`).
    fn on_monitor_down(&mut self, ref_: &Ref) {
        let Some(name) = self.ref_to_name.get(ref_).cloned() else {
            return;
        };
        self.take_registration(&name);
        debug_assert!(
            self.indexes_mirror_registry(),
            "global registry reverse indexes drifted on MonitorDown"
        );
    }

    /// Whether `pid_to_names` and `ref_to_name` still mirror `registry`.
    ///
    /// The indexes are only correct while every mutation of `registry`
    /// mutates them too. Drift in `ref_to_name` strands a registration a
    /// `DOWN` can no longer reach (the leak this design exists to close);
    /// drift in `pid_to_names` makes the duplicate-pid gate answer for a
    /// registration that is gone, or miss one that is not. Every mutation
    /// path asserts this under `debug_assert!`, so the workspace's own tests
    /// are the guard. It costs `O(N)` with a name clone-free multiset build
    /// -- precisely what the indexes exist to avoid -- so it never runs in a
    /// release build.
    fn indexes_mirror_registry(&self) -> bool {
        // An empty vector is a leak, not a mirror: the multiset comparison
        // below would pass with the pid's key still resident.
        if self.pid_to_names.values().any(|names| names.is_empty()) {
            return false;
        }
        let mut forward: HashMap<(&Pid, &Term), usize> = HashMap::new();
        for (name, reg) in &self.registry {
            *forward.entry((&reg.pid, name)).or_default() += 1;
        }
        let mut reverse: HashMap<(&Pid, &Term), usize> = HashMap::new();
        for (pid, names) in &self.pid_to_names {
            for name in names {
                *reverse.entry((pid, name)).or_default() += 1;
            }
        }
        if forward != reverse {
            return false;
        }

        if self.ref_to_name.len() != self.registry.len() {
            return false;
        }
        self.ref_to_name.iter().all(|(ref_, name)| {
            self.registry
                .get(name)
                .is_some_and(|reg| reg.monitor == *ref_)
        })
    }
}
