//! [`GlobalHost`]: the local `global` name registry, generic over the
//! [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) seam (ADR 0034).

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
/// `whereis_name`, and `send` on the local node. The same logic serves
/// `erly-node-blocking`, `erly-node-tokio`, and a bring-your-own cooperative
/// scheduler (e.g. DREAM): the host is a pure registry that queries the
/// substrate only for pid liveness and local/remote routing.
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
/// See `docs/crates/erly-global-host-core.md` Out-of-scope for the
/// deferred trigger.
///
/// # OTP reference
///
/// - `global:register_name/2`: `global.erl:399-466`
/// - `global:unregister_name/1`: `global.erl:484-500`
/// - `global:whereis_name/1`: `global.erl:380-383`
/// - `global:send/2`: `global.erl:360-373`
/// - `global:where/1` (liveness): `global.erl:2070-2082`
///
/// Layer 8 per `crates/xtask/src/main.rs::layer_map`.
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
    /// whose registered LOCAL pid has died (its mailbox is no longer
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
    /// Idempotent: returns `Ok(())` whether or not `name` was registered,
    /// matching OTP `global:unregister_name/1`, which returns `ok` in both the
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
    /// (creation-aware) gate on `NodeSubstrate::is_process_alive`; a dead local
    /// pid returns `None` even though the registry still holds the entry. Remote
    /// pids are returned as-is -- liveness of remote pids is the responsibility
    /// of the owning node.
    ///
    /// # Why creation-aware local-pid identity is correct here
    ///
    /// OTP's `where/1` compares `node(Pid) == node()` -- the node name atom
    /// only -- because OTP cannot have two incarnations of the same node alive
    /// at once to disambiguate. erly's `is_local_pid` additionally compares the
    /// creation counter. Within a single `Node` instance, every local pid this
    /// crate registers shares that Node's creation; a "same node name, different
    /// creation" pid (a previous incarnation) cannot arise through this crate's
    /// API. The creation-aware test is therefore strictly more correct: a
    /// stale-incarnation pid that does sneak in (e.g. a hand-fabricated pid in a
    /// test) is treated as remote and returned as-is, exactly as OTP would treat
    /// a pid from a genuinely remote node.
    ///
    /// A substrate models a live local process as one with a subscribed mailbox.
    /// A pid that was allocated but never subscribed, or whose mailbox was
    /// unsubscribed, reads as not alive.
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

    /// Send `message` to the pid registered under `name`.
    ///
    /// Returns `Err(NotRegistered)` if `name` has no live registered pid --
    /// either the name is absent, or its registered LOCAL pid is dead. This
    /// mirrors OTP `global:send/2`, which delegates to `whereis_name/1` (and
    /// through it the `where/1` liveness check) and exits with
    /// `{badarg, {Name, Msg}}` when it returns `undefined`
    /// (`global.erl:360-373`). We delegate to
    /// [`whereis_name`](Self::whereis_name) for the same liveness gate and
    /// surface a typed error rather than routing a message to a dead pid.
    ///
    /// Local-vs-remote routing uses `NodeSubstrate::is_local_pid`, which checks
    /// both the node name atom AND the creation counter. See the rationale on
    /// [`whereis_name`](Self::whereis_name) for why creation-awareness is
    /// correct within a single Node incarnation.
    ///
    /// OTP `global:send/2` searches the cluster-wide ETS table; this
    /// implementation is local-only.
    ///
    /// Reference: `global.erl:360-373`, `global.erl:2070-2082`.
    pub fn send<S: NodeSubstrate>(
        &self,
        substrate: &mut S,
        name: &Term,
        message: Term,
    ) -> Result<(), SubErr<S>> {
        // OTP send/2 delegates to whereis_name/1 for the where/1 liveness
        // check: a dead local pid reads as undefined and produces {badarg,...}.
        let pid =
            self.whereis_name(substrate, name)
                .ok_or_else(|| GlobalHostError::NotRegistered {
                    name: Box::new(name.clone()),
                })?;

        let target = if substrate.is_local_pid(&pid) {
            SendTarget::LocalPid(pid)
        } else {
            SendTarget::RemotePid(pid)
        };
        substrate
            .send(target, message)
            .map_err(GlobalHostError::Substrate)?;
        Ok(())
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
