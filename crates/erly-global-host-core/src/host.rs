//! [`GlobalHost`]: the local `global` name registry, generic over the
//! [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) seam.

use std::collections::HashMap;

use erly_etf::Term;
use erly_node_substrate::{NodeSubstrate, SendTarget};
use erly_symbols::Pid;

use crate::error::GlobalHostError;

/// `GlobalHostError` specialised to a substrate's error.
type SubErr<S> = GlobalHostError<<S as NodeSubstrate>::Error>;

/// A local `global` name registry, generic over the substrate.
///
/// `GlobalHost` maintains a local name-to-pid registry in the style of OTP's
/// `global` module. It supports `register_name`, `unregister_name`,
/// `whereis_name`, and `send` on the local node. The host is a pure registry
/// that queries the substrate only for pid liveness and local/remote routing,
/// so the same logic serves `erly-node-blocking`, `erly-node-tokio`, and a
/// bring-your-own substrate.
///
/// The host holds no mailbox and no self pid -- it is a pure data structure --
/// so it is constructed with [`new`](Self::new) (no substrate); the substrate
/// is passed per operation that needs it (`register_name`, `whereis_name`,
/// `send`).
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
/// # OTP reference
///
/// - `global:register_name/2`: `global.erl:399-466`
/// - `global:unregister_name/1`: `global.erl:484-500`
/// - `global:whereis_name/1`: `global.erl:380-383`
/// - `global:send/2`: `global.erl:360-373`
/// - `global:where/1` (liveness): `global.erl:2070-2082`
#[derive(Debug, Default)]
pub struct GlobalHost {
    /// The local name registry: name term -> pid.
    registry: HashMap<Term, Pid>,
    /// When `true`, a pid may hold more than one name (OTP's
    /// `global_multi_name_action = allow`). Default `false` matches OTP's
    /// default of `error`, which rejects duplicate-pid registration.
    allow_multi_name: bool,
}

impl GlobalHost {
    /// Create a new `GlobalHost` with OTP-default duplicate-name behavior
    /// (reject registering one pid under a second name).
    ///
    /// The registry starts empty. No substrate is needed: the host is a pure
    /// registry, and the substrate is consulted only by the per-operation
    /// liveness / routing queries.
    pub fn new() -> Self {
        GlobalHost {
            registry: HashMap::new(),
            allow_multi_name: false,
        }
    }

    /// Create a new `GlobalHost` that permits one pid to hold multiple names.
    ///
    /// Mirrors OTP's kernel-wide `global_multi_name_action = allow` escape
    /// hatch (`global.erl:468-482`, `check_dupname`). The OTP default is
    /// `error` (use [`new`](Self::new) for that). With this constructor,
    /// `register_name` skips the dup-pid check and a pid may be registered
    /// under any number of distinct names.
    ///
    /// Reference: `global.erl:468-482` (`check_dupname`, `{ok, allow}` branch).
    pub fn new_allowing_multi_name() -> Self {
        GlobalHost {
            registry: HashMap::new(),
            allow_multi_name: true,
        }
    }

    /// Register `name` -> `pid` in the local registry.
    ///
    /// Returns `Err(AlreadyRegistered)` if the name is already taken by a
    /// *live* pid. Mirroring OTP `where/1` (`global.erl:2070-2082`), a name
    /// whose registered local pid has died (its mailbox is no longer
    /// subscribed) is treated as free: the new registration overwrites the
    /// stale entry. This prevents a crashed-without-unregister process from
    /// permanently leaking its name slot.
    ///
    /// Returns `Err(PidAlreadyRegistered)` if `pid` is already registered
    /// under a different name and this host was built with [`new`]
    /// (OTP default `global_multi_name_action = error`). A host built with
    /// [`new_allowing_multi_name`] skips this check
    /// (`global_multi_name_action = allow`).
    ///
    /// OTP `global:register_name/2` performs a cluster-wide transaction; this
    /// implementation is local-only.
    ///
    /// [`new`]: Self::new
    /// [`new_allowing_multi_name`]: Self::new_allowing_multi_name
    ///
    /// # Errors
    ///
    /// - [`AlreadyRegistered`](GlobalHostError::AlreadyRegistered): the name
    ///   is held by a live pid.
    /// - [`PidAlreadyRegistered`](GlobalHostError::PidAlreadyRegistered): the
    ///   pid already holds a different name and this host rejects multi-name
    ///   registrations.
    /// - [`Substrate`](GlobalHostError::Substrate): the liveness query failed.
    ///
    /// Reference: `global.erl:454-466`, `global.erl:468-482`,
    /// `global.erl:2070-2082`.
    pub fn register_name<S: NodeSubstrate>(
        &mut self,
        name: Term,
        pid: Pid,
        substrate: &S,
    ) -> Result<(), SubErr<S>> {
        // OTP `where(Name) =:= undefined` gate: a name registered to a dead
        // local pid is considered free. Liveness is creation-aware
        // (`NodeSubstrate::is_process_alive`); see the rationale on
        // `whereis_name` for why comparing creation (not just node name) is
        // correct within a single Node incarnation.
        if let Some(existing) = self.registry.get(&name)
            && substrate.is_process_alive(existing)
        {
            return Err(GlobalHostError::AlreadyRegistered {
                name: Box::new(name),
            });
        }
        if !self.allow_multi_name
            && let Some((existing_name, _)) = self.registry.iter().find(|(_, v)| **v == pid)
            && substrate.is_process_alive(&pid)
        {
            return Err(GlobalHostError::PidAlreadyRegistered {
                pid,
                existing_name: Box::new(existing_name.clone()),
            });
        }
        self.registry.insert(name, pid);
        Ok(())
    }

    /// Remove the registration for `name`.
    ///
    /// Idempotent: a no-op whether or not `name` was registered, matching
    /// OTP `global:unregister_name/1`, which returns `ok` in both the
    /// `undefined` (unknown name) and registered branches
    /// (`global.erl:484-500`). Callers that need to distinguish "was it
    /// registered?" call [`whereis_name`](Self::whereis_name) first.
    ///
    /// Takes no substrate: it is a pure registry mutation.
    ///
    /// Reference: `global.erl:484-500`.
    pub fn unregister_name(&mut self, name: &Term) {
        self.registry.remove(name);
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
    pub fn whereis_name<S: NodeSubstrate>(&self, substrate: &S, name: &Term) -> Option<Pid> {
        let pid = self.registry.get(name)?;
        // OTP global.erl:2070-2082 where/1: local pids gate on liveness;
        // remote pids return as-is.
        if substrate.is_local_pid(pid) && !substrate.is_process_alive(pid) {
            return None;
        }
        Some(pid.clone())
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
    pub fn send<S: NodeSubstrate>(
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

    /// Return the number of locally-registered names.
    ///
    /// Counts raw registry entries, including any whose local pid has since
    /// died but has not yet been overwritten or unregistered.
    pub fn registered_count(&self) -> usize {
        self.registry.len()
    }

    /// Return all locally-registered names.
    ///
    /// Returns raw registry keys, including any whose local pid has since
    /// died. Filter through [`whereis_name`](Self::whereis_name) for a
    /// liveness-checked view.
    pub fn registered_names(&self) -> Vec<Term> {
        self.registry.keys().cloned().collect()
    }
}
