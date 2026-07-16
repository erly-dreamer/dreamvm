//! Incoming distribution control-message router.
//!
//! Translates decoded `erly_erldist::DistMessage` variants into DREAM process
//! operations: mailbox delivery, signal queue insertions, and monitor table
//! updates.  This is the seam between the dist protocol and the process model.
//!
//! # Design
//!
//! `route_message` is a pure function: it takes the decoded message, the local
//! process table, and the atom table, then applies the BEAM-faithful routing
//! rules.  No I/O; no async.  The caller (`DistClient`) drives the connection
//! loop and calls this function for each `DistEvent::Message`.
//!
//! # OTP citations
//!
//! - `SEND` / `SEND_SENDER` routing: `dist.c case DOP_SEND` (line 2519)
//!   -- `erts_proc_lookup` + `erts_queue_message`.
//! - `EXIT` / `EXIT2` routing: `dist.c case DOP_EXIT` (line 2747); signal pushed via
//!   `erts_proc_sig_send_exit` which enqueues onto the signal queue
//!   (`erl_proc_sig_queue.c`).
//! - `LINK` routing: `dist.c case DOP_LINK` (line 2223); `erts_proc_sig_send_link`.
//! - `MONITOR_P` routing: `dist.c case DOP_MONITOR_P` (line 2340); `erts_proc_sig_send_monitor`.
//! - `MONITOR_P_EXIT` routing: `dist.c case DOP_MONITOR_P_EXIT` (line 2688); `erts_proc_sig_send_monitor_down`.
//! - `DEMONITOR_P` routing: `dist.c:2414-2459` (case DOP_DEMONITOR_P); for a
//!   pid target `erts_proc_sig_send_dist_demonitor` removes the monitor entry.
//! - `UNLINK_ID` / `UNLINK_ID_ACK`: `dist.c:2476-2499`; OTP-23 unlink protocol.
//! - `REG_SEND`: `dist.c:2453-2460`; lookup the registered name, queue the message.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_process::{
    DistSpawnLinkOutcome, DistSpawnOutcome, ExitReason, MonitorNodesOpts, MonitorObject,
    PendingDistDemonitor, PendingDistRelationshipNoproc, PendingDistSpawnLink, ProcessTable,
    RegName, SeqTraceToken, signal_queue::Signal,
};
use dreamvm_resources::{
    DistEvent, DistInboxNodeDownCause, DistInboxSender, DistMonitorObject, DistMonitorRecipient,
};
use dreamvm_term::{OffHeapTerm, Pid as DreamPid, Ref as DreamRef, ReprView, Term};

#[inline]
fn transfer_term(term: Term) -> OffHeapTerm {
    OffHeapTerm::detach(&term)
}
use erly_erldist::{AltactTarget, SpawnOption, SpawnReplyFlags, SpawnResult};
use erly_erldist_tokio::{DistMessage, MonitorTarget};
use erly_symbols::{Atom as ErlAtom, Pid as ErlPid, Port as ErlPort, Ref as ErlRef};

use crate::error::DistError;
use crate::term_conv::etf_to_dream;

// ---------------------------------------------------------------------------
// Local-pid creation normalization
// ---------------------------------------------------------------------------

/// Normalize an inbound-from-dist local pid for process-table lookup,
/// with real stale-incarnation detection.
///
/// DREAM's `PidGenerator` mints local pids with `creation = 0`.  When a peer
/// node receives one of those pids (after `LocalNodeIdentity::resolve` has
/// stamped the EPMD creation onto it) and later sends a message *back* to
/// that pid, the `to` field in the SEND / SEND_SENDER control tuple carries
/// the EPMD-assigned creation (e.g. `creation = 4`).  DREAM's process table
/// stores the canonical key with `creation = 0`, so the HashMap lookup must
/// strip the wire creation before consulting the table.
///
/// `local_creation` is the EPMD-assigned creation for the *current* node
/// incarnation (from `LocalNodeIdentity::creation`).  Pass `0` when the node
/// has not yet registered with EPMD (non-distributed VM, or client-only mode
/// before the first `connect`).
///
/// # Return value
///
/// - `Some(stripped)` -- the pid is from the current (or pre-registration)
///   incarnation; `stripped` has `creation = 0` and is safe to use as a
///   process-table key.
/// - `None` -- the pid carries a creation that does not match the current
///   node incarnation.  The pid refers to a process on a *previous* (or
///   future) restart of this node.  The caller must treat it as dead
///   (drop the signal, or reply `noproc` for monitors).
///
/// # Stale-pid rules
///
/// | pid.creation() | local_creation | outcome |
/// |---|---|---|
/// | 0 | any | accept -- pre-EPMD or already-stripped pid |
/// | N > 0 | 0 | accept -- node not yet EPMD-registered; cannot tell stale from live |
/// | N > 0 | N (match) | accept -- current incarnation |
/// | N > 0 | M != N | **reject** -- stale incarnation |
///
/// This mirrors `erts_this_node` comparison in OTP's `dec_is_this_node`
/// (`external.c`): a pid whose sysname matches the local node but whose
/// creation differs from `erts_this_node->creation` is treated as an
/// *external* (stale) pid, never routed to an internal process slot.
///
/// # OTP source
///
/// `external.c::dec_is_this_node` -- accepts only when `creation ==
/// erts_this_node->creation` (or the INTERNAL_LOCAL_SYSNAME sentinel for
/// legacy pids with creation `0`).  `erts_proc_lookup` (dist.c fast path):
/// `is_internal_pid` + slot lookup; the internal representation carries no
/// creation, so all post-handshake internal lookups ignore it.
pub(crate) fn normalize_inbound_pid(pid: ErlPid, local_creation: u32) -> Option<ErlPid> {
    let creation = pid.creation();

    // creation=0: pre-EPMD / already-stripped; always accept.
    if creation == 0 {
        return Some(pid); // already has the canonical key form
    }

    // local_creation=0: node not yet registered with EPMD; accept any non-zero
    // creation rather than treating everything as stale.
    if local_creation == 0 {
        return Some(ErlPid::new(pid.node().clone(), pid.id(), pid.serial(), 0));
    }

    // Both non-zero: compare incarnations.
    if creation == local_creation {
        Some(ErlPid::new(pid.node().clone(), pid.id(), pid.serial(), 0))
    } else {
        // Stale incarnation: previous or future node restart.
        None
    }
}

/// Normalize an inbound-from-dist local pid without stale detection.
///
/// Strips the creation field unconditionally, regardless of whether the
/// incoming creation matches the current node incarnation.  Use this only
/// where the operation is idempotent with respect to stale pids -- specifically
/// removal / lookup paths where the worst case is a no-op:
///
/// - `UNLINK_ID` / `DEMONITOR_P` removals from `dist_links` / `dist_monitors`:
///   stripping unconditionally is correct because a removal for a pid that was
///   never recorded (stale) is a harmless no-op.
/// - The legacy `route_message` path (still used as a fallback for message
///   types not yet migrated to `collect_dist_events + apply_events_to_table`).
/// - Tests that do not need to exercise stale detection.
///
/// All *insert* paths in the Q2 connection-level bookkeeping (`LINK`,
/// `MONITOR_P`) and all signal-delivery paths (`collect_dist_events`) use
/// [`normalize_inbound_pid`] instead.
///
/// # OTP source
///
/// See `normalize_inbound_pid` for the authoritative OTP reference.
pub(crate) fn strip_creation(pid: ErlPid) -> ErlPid {
    ErlPid::new(pid.node().clone(), pid.id(), pid.serial(), 0)
}

/// Normalize an inbound-from-dist local monitor/alias ref to the creation-0
/// key shape `monitors_in` / `alias_table` are keyed under.
///
/// DREAM mints monitor / alias / `make_ref` refs creation-0 via `fresh_ref`,
/// and the lookup tables key on that exact `(node, creation = 0, ids)` shape.
/// On the wire-send path `LocalNodeIdentity::resolve` stamps the EPMD creation
/// onto a local ref; when a peer bounces that ref back in a DOP_DEMONITOR_P,
/// DOP_ALIAS_SEND, or an ALTACT alias-exit, the inbound ref carries the EPMD
/// creation. A lookup keyed on the wire ref then MISSES the creation-0 entry --
/// the same failure the timer-ref fix established for `make_ref`-keyed timers.
///
/// This is the ref analogue of [`normalize_inbound_pid`], with one disposition
/// difference: a ref the demonitor/alias path cannot resolve is a *harmless
/// no-op* (the lookup misses and nothing is removed / delivered), not a dropped
/// signal. So a stale-incarnation or foreign-node ref is returned **unchanged**
/// rather than mapped to `None`: it still will not match a live entry, which is
/// exactly OTP's behaviour (an external ref never keys an internal monitor).
///
/// # Rules (`creation` is the inbound ref's creation)
///
/// - A ref naming another node stays external, including its creation. Remote
///   monitor refs must distinguish node incarnations.
/// - A creation-zero local ref is already canonical.
/// - A stamped local ref is re-minted with creation zero when it matches the
///   current incarnation, or while the node is not registered yet.
/// - A local ref from another creation stays unchanged so lookup misses.
///
/// # OTP source
///
/// `external.c::dec_is_this_node` (`external.c:3107`) accepts an inbound ref as
/// *internal* iff `sysname == erts_this_node->sysname && creation ==
/// erts_this_node->creation` (or the `INTERNAL_LOCAL_SYSNAME` sentinel). The
/// `NEWER_REFERENCE_EXT` decode (`external.c:4769`) then calls `make_internal_ref`
/// for an internal ref, **dropping the creation** so the monitor/alias tree keys
/// on the id words alone (`dist.c:2444` `erts_monitor_tree_lookup`). A foreign
/// creation stays external and never matches a local entry. DREAM performs the
/// equivalent normalization at the collect boundary instead of decode time --
/// the same place [`normalize_inbound_pid`] strips inbound pids.
pub(crate) fn normalize_inbound_ref(
    ref_: ErlRef,
    local_node: Option<&ErlAtom>,
    local_creation: u32,
) -> ErlRef {
    // A monitor ref sent by another node belongs to that node. Keep its
    // creation: stripping it would alias two incarnations of the remote node.
    if local_node.is_some_and(|node| node != ref_.node()) {
        return ref_;
    }

    let creation = ref_.creation();

    // creation=0: already the canonical key shape.
    if creation == 0 {
        return ref_;
    }

    // A stamped creation that does not match the current incarnation (and the
    // node IS registered) is a stale/foreign ref: leave it so the lookup misses.
    // `local_creation == 0` means the node is not yet EPMD-registered, so any
    // stamped ref is treated as live (cannot distinguish stale from current).
    if local_creation != 0 && creation != local_creation {
        return ref_;
    }

    // Wire round-trip shape: strip the stamped creation back to the creation-0
    // key the entry was registered under. `Ref::new` only errors on an
    // out-of-range id-word count, which `ref_` already satisfies; fall back to
    // the original on the impossible error rather than panicking on the route
    // path (a lookup miss is the worst case).
    ErlRef::new(ref_.node().clone(), 0, ref_.ids()).unwrap_or(ref_)
}

/// Strip a ref's creation unconditionally, for the legacy `route_message`
/// path which has no `local_creation` to compare against.
///
/// The ref analogue of [`strip_creation`]: used only on demonitor / alias
/// *removal* and *lookup* sites where a ref that does not match a live entry is
/// a harmless no-op. The live daemon path ([`collect_dist_events`]) uses
/// [`normalize_inbound_ref`] with real stale-incarnation detection instead.
fn strip_ref_creation(ref_: &ErlRef) -> ErlRef {
    ErlRef::new(ref_.node().clone(), 0, ref_.ids()).unwrap_or_else(|_| ref_.clone())
}

/// Whether an inbound pid/port/ref identified by `(node, creation)` is a
/// THIS-NODE term that round-tripped through a peer and should have its creation
/// stripped back to the canonical `0` key shape.
///
/// Node-aware (unlike the creation-only envelope normalizers, which only ever
/// see this-node identity in the `to`/`ref_`/`alias` slot): a payload can carry
/// a peer's pid whose creation *coincidentally* equals our own incarnation's
/// (EPMD creations are not globally unique), so the node atom is the load-bearing
/// discriminator. Strip iff the node atom matches ours AND the creation is the
/// live one (or already `0`, or we are not yet registered). A foreign node is
/// never stripped -- its creation is real identity (the task's invariant).
fn is_this_node_roundtrip(
    node: &ErlAtom,
    creation: u32,
    local_node: &ErlAtom,
    local_creation: u32,
) -> bool {
    if node != local_node {
        return false;
    }
    // Our-node term: creation 0 is already canonical; a live-creation round-trip
    // strips; an unregistered node (local_creation 0) has no live creation so any
    // value is treated as ours. A non-matching non-zero creation on our own node
    // atom is a stale incarnation -- left so the (correctly missing) lookup fails.
    creation == 0 || local_creation == 0 || creation == local_creation
}

/// Walk an inbound message payload and normalize every THIS-NODE pid / port /
/// ref's creation back to `0` -- the symmetric inverse of the outbound
/// [`LocalNodeIdentity::resolve`](crate::local_identity::LocalNodeIdentity::resolve),
/// which stamps the live EPMD creation onto every local term during the
/// `dream->etf` walk.
///
/// # Why this exists
///
/// The envelope identity fields (`to` / `from` / `alias` / `ref_`) are
/// normalized at each [`collect_dist_events`] arm. But a this-node pid / port /
/// ref nested *inside* the message payload (e.g. `{kill_child, ChildPid}`, a
/// captured `self()` in a closure, a reply pid in a tuple) also comes back from
/// a real peer bearing the live creation the outbound encoder stamped. Without
/// this inverse the receiver decodes a this-node pid with creation `N`; a
/// later `Pid ! Msg` / monitor / link against it then misses the creation-0
/// process-table key, silently dropping the operation. This was invisible
/// DREAM<->DREAM (both tolerate creation `0` on the wire) and surfaced only
/// against a real C BEAM peer, which echoes DREAM's live creation back.
///
/// The container set walked here mirrors `LocalNodeIdentity::resolve` exactly
/// (tuple / list / map / fun env / native-record), so the two are true
/// inverses: whatever the outbound walk stamps, this strips. Foreign-node and
/// stale-incarnation identities are preserved -- real identity (see
/// [`is_this_node_roundtrip`]).
fn normalize_inbound_payload(
    term: erly_etf::Term,
    local_node: &ErlAtom,
    local_creation: u32,
) -> erly_etf::Term {
    use erly_etf::Term as EtfTerm;
    let recur = |t| normalize_inbound_payload(t, local_node, local_creation);
    match term {
        EtfTerm::Pid(p)
            if is_this_node_roundtrip(p.node(), p.creation(), local_node, local_creation) =>
        {
            EtfTerm::Pid(ErlPid::new(p.node().clone(), p.id(), p.serial(), 0))
        }
        EtfTerm::Port(p)
            if is_this_node_roundtrip(p.node(), p.creation(), local_node, local_creation) =>
        {
            EtfTerm::Port(ErlPort::new(p.node().clone(), p.id(), 0))
        }
        EtfTerm::Reference(r)
            if is_this_node_roundtrip(r.node(), r.creation(), local_node, local_creation) =>
        {
            match ErlRef::new(r.node().clone(), 0, r.ids()) {
                Ok(stripped) => EtfTerm::Reference(stripped),
                Err(_) => EtfTerm::Reference(r),
            }
        }
        EtfTerm::Tuple(elems) => EtfTerm::Tuple(elems.into_iter().map(recur).collect()),
        EtfTerm::List { elements, tail } => EtfTerm::List {
            elements: elements.into_iter().map(recur).collect(),
            tail: Box::new(recur(*tail)),
        },
        EtfTerm::Map(pairs) => EtfTerm::Map(
            pairs
                .into_iter()
                .map(|(k, v)| (recur(k), recur(v)))
                .collect(),
        ),
        EtfTerm::NewFun(f) => EtfTerm::NewFun(erly_etf::NewFun {
            pid: match normalize_inbound_payload(EtfTerm::Pid(f.pid), local_node, local_creation) {
                EtfTerm::Pid(p) => p,
                _ => unreachable!("normalize of a Pid yields a Pid"),
            },
            free_vars: f.free_vars.into_iter().map(recur).collect(),
            ..f
        }),
        EtfTerm::NativeRecord(r) => EtfTerm::NativeRecord(erly_etf::NativeRecord {
            fields: r
                .fields
                .into_iter()
                .map(|(name, value)| (name, recur(value)))
                .collect(),
            ..r
        }),
        other => other,
    }
}

/// Decode an inbound peer payload to a DREAM term, first normalizing every
/// this-node pid / port / ref's creation back to `0` (see
/// [`normalize_inbound_payload`]) when the local node identity is known. The
/// payload-carrying counterpart to the envelope normalizers; the single choke
/// point every `collect_dist_events` message/payload decode routes through so a
/// nested this-node identity is restored to its table-key shape before the
/// scheduler ever looks it up.
///
/// `local_node` is `None` only for a non-distributed VM / unit-test caller with
/// no registered identity; the nested normalization is then a no-op (there is no
/// "this node" to match), and decoding proceeds verbatim.
fn decode_inbound_payload(
    payload: &erly_etf::Term,
    atom_table: &Arc<AtomTable>,
    local_node: Option<&ErlAtom>,
    local_creation: u32,
) -> Result<Option<Term>, DistError> {
    match local_node {
        Some(node) => etf_to_dream_checked(
            &normalize_inbound_payload(payload.clone(), node, local_creation),
            atom_table,
        ),
        None => etf_to_dream_checked(payload, atom_table),
    }
}

/// Structured trace for pg / data_publisher protocol payloads at the router
/// boundary.
///
/// Enable with `DREAM_LOG=dreamvm_distribution::pg_payload=trace`. Emits the
/// tag (first tuple element atom), the Peer pid (second element for
/// sync/local_data/update/join/leave), and a one-line summary of the body
/// (group memberships for sync/local_data; group + pids for join/leave).
///
/// Unwraps `$gen_cast` wrappers so handle_cast-shaped payloads surface
/// at the inner tag. See `docs/process/plan.md` Phase 6.3 narrative for the
/// diagnostic role: this trace localised the broadcast-wedge cause to the
/// receiver-side `handle_sync` substrate gap.
pub(crate) fn trace_pg_payload(
    msg: &erly_etf::Term,
    kind: &str,
    target_label: &str,
    target_id: u32,
) {
    use erly_etf::Term as EtfTerm;
    if !tracing::enabled!(target: "dreamvm_distribution::pg_payload", tracing::Level::TRACE) {
        return;
    }
    let EtfTerm::Tuple(fields) = msg else {
        return;
    };
    if fields.is_empty() {
        return;
    }
    let EtfTerm::Atom(tag) = &fields[0] else {
        return;
    };
    let tag_str = tag.as_str();
    if !matches!(
        tag_str,
        "sync" | "local_data" | "update" | "join" | "leave" | "discover" | "$gen_cast"
    ) {
        return;
    }
    let (effective_tag, payload_fields): (String, &[EtfTerm]) =
        if tag_str == "$gen_cast" && fields.len() >= 2 {
            if let EtfTerm::Tuple(inner) = &fields[1]
                && let Some(EtfTerm::Atom(inner_tag)) = inner.first()
            {
                (inner_tag.as_str().to_owned(), inner.as_slice())
            } else {
                return;
            }
        } else {
            (tag_str.to_owned(), fields.as_slice())
        };
    if !matches!(
        effective_tag.as_str(),
        "sync" | "local_data" | "update" | "join" | "leave" | "discover"
    ) {
        return;
    }
    let peer = if payload_fields.len() >= 2 {
        match &payload_fields[1] {
            EtfTerm::Pid(p) => format!("pid({}@{})", p.id(), p.node().as_str()),
            _ => "?".to_owned(),
        }
    } else {
        "-".to_owned()
    };
    let body = summarize_pg_body(&effective_tag, &payload_fields[2..]);
    tracing::trace!(
        target: "dreamvm_distribution::pg_payload",
        kind,
        target_label,
        target_id,
        tag = effective_tag.as_str(),
        peer,
        body,
        "pg_payload",
    );
}

fn summarize_pg_body(tag: &str, body: &[erly_etf::Term]) -> String {
    use erly_etf::Term as EtfTerm;
    match tag {
        "sync" | "local_data" => match body.first() {
            Some(EtfTerm::List { elements, .. }) => {
                let pairs: Vec<String> = elements
                    .iter()
                    .filter_map(|e| {
                        let EtfTerm::Tuple(t) = e else { return None };
                        if t.len() < 2 {
                            return None;
                        }
                        let name = match &t[0] {
                            EtfTerm::Atom(a) => a.as_str().to_owned(),
                            EtfTerm::Binary(b) => format!("<<{}bytes>>", b.len()),
                            _ => "?".to_owned(),
                        };
                        let pids = pids_from_etf(&t[1]);
                        Some(format!("{name}=[{}]", pids.join(",")))
                    })
                    .collect();
                if pairs.is_empty() {
                    "groups=[]".to_owned()
                } else {
                    format!("groups=[{}]", pairs.join("; "))
                }
            }
            Some(EtfTerm::Nil) => "groups=[]".to_owned(),
            _ => "groups=?".to_owned(),
        },
        "join" => {
            let group = match body.first() {
                Some(EtfTerm::Atom(a)) => a.as_str().to_owned(),
                _ => "?".to_owned(),
            };
            let pids = if let Some(pid_term) = body.get(1) {
                pids_from_etf(pid_term)
            } else {
                vec![]
            };
            format!("group={group} pids=[{}]", pids.join(","))
        }
        "leave" => {
            let pids = if let Some(pid_term) = body.first() {
                pids_from_etf(pid_term)
            } else {
                vec![]
            };
            format!("pids=[{}]", pids.join(","))
        }
        _ => String::new(),
    }
}

fn pids_from_etf(t: &erly_etf::Term) -> Vec<String> {
    use erly_etf::Term as EtfTerm;
    let mut out = Vec::new();
    match t {
        EtfTerm::Pid(p) => out.push(format!("{}@{}", p.id(), p.node().as_str())),
        EtfTerm::List { elements, .. } => {
            for e in elements {
                if let EtfTerm::Pid(p) = e {
                    out.push(format!("{}@{}", p.id(), p.node().as_str()));
                }
            }
        }
        _ => {}
    }
    out
}

/// Diagnostic trace for inbound OTP `global` protocol messages (the
/// nodeup-driven `init_connect` / resolver-locker exchange). Enable with:
///   DREAM_LOG=dreamvm_distribution::global_payload=trace
///
/// Unwraps the `$gen_cast` wrapper (`gen_server:cast` -> `{'$gen_cast', Inner}`)
/// so the inner protocol tag surfaces, then logs the tag (`init_connect`,
/// `lock_set`, `exchange`, `resolved`, `lock_is_set`, `exchange_ops`,
/// `new_nodes`, `in_sync`, ...). The tag set is from `global.erl` handle_cast /
/// handle_info clauses (kernel 11.0.1).
pub(crate) fn trace_global_payload(msg: &erly_etf::Term, to_name: &str) {
    use erly_etf::Term as EtfTerm;
    if to_name != "global_name_server" {
        return;
    }
    if !tracing::enabled!(target: "dreamvm_distribution::global_payload", tracing::Level::TRACE) {
        return;
    }
    let EtfTerm::Tuple(fields) = msg else {
        tracing::trace!(
            target: "dreamvm_distribution::global_payload",
            shape = "non-tuple",
            "global_payload",
        );
        return;
    };
    let Some(EtfTerm::Atom(tag)) = fields.first() else {
        return;
    };
    let tag_str = tag.as_str();
    // Unwrap gen_server:cast wrapper.
    let (effective_tag, payload) = if tag_str == "$gen_cast" && fields.len() >= 2 {
        if let EtfTerm::Tuple(inner) = &fields[1] {
            match inner.first() {
                Some(EtfTerm::Atom(inner_tag)) => (inner_tag.as_str().to_owned(), inner.as_slice()),
                _ => ("$gen_cast(?)".to_owned(), fields.as_slice()),
            }
        } else {
            ("$gen_cast(?)".to_owned(), fields.as_slice())
        }
    } else {
        (tag_str.to_owned(), fields.as_slice())
    };
    // Summarise the second element (usually the sending Node atom or a pid).
    let arg1 = payload.get(1).map(summarize_global_arg).unwrap_or_default();
    tracing::trace!(
        target: "dreamvm_distribution::global_payload",
        tag = effective_tag.as_str(),
        arg1 = %arg1,
        arity = payload.len(),
        "global_payload",
    );
}

fn summarize_global_arg(t: &erly_etf::Term) -> String {
    use erly_etf::Term as EtfTerm;
    match t {
        EtfTerm::Atom(a) => a.as_str().to_owned(),
        EtfTerm::Pid(p) => format!("pid({}@{})", p.id(), p.node().as_str()),
        EtfTerm::Tuple(fields) => format!("tuple/{}", fields.len()),
        EtfTerm::List { .. } => "list".to_owned(),
        EtfTerm::Nil => "[]".to_owned(),
        other => format!("{other:?}"),
    }
}

// ---------------------------------------------------------------------------
// collect_dist_events -- push DistEvents without touching ProcessTable
// ---------------------------------------------------------------------------

/// Thin wrapper around `etf_to_dream` for distribution frame decoding.
///
/// - `Ok(Some(term))`: successful conversion.
/// - `Ok(None)`: conversion failed for a benign reason (unsupported shape,
///   malformed bytes); the caller should silently drop the message.
/// - `Err(DistError::AtomCapExceeded)`: the node atom table is full. The
///   caller **must** close the peer connection rather than silently dropping
///   the message -- a flooding peer could exhaust the table indefinitely.
///
/// OTP reference: `erts/emulator/beam/external.c` `erts_atom_put` returns
/// `THE_NON_VALUE` when the table is full; `erts_dist_command/3` tears down
/// the connection when the decode fails.
fn etf_to_dream_checked(
    etf: &erly_etf::Term,
    atom_table: &Arc<AtomTable>,
) -> Result<Option<dreamvm_term::Term>, DistError> {
    match etf_to_dream(etf, atom_table) {
        Ok(term) => Ok(Some(term)),
        Err(DistError::AtomCapExceeded { .. }) => Err(DistError::AtomCapExceeded { cap: 0 }),
        Err(_) => Ok(None), // benign error: unsupported shape, etc.
    }
}

/// Push one decoded distribution message onto a [`DistInboxSender`] as a
/// [`DistEvent`], without touching `ProcessTable`.
///
/// This is the dist-coordinator half of the task-#5 decoupling: all ETF->DREAM
/// term conversion and pid normalization happen here; the scheduler receives
/// ready-to-apply values via the inbox and performs all `ProcessTable`
/// mutations itself at slot entry.
///
/// # Stale-pid detection (task #92)
///
/// `local_creation` is the EPMD-assigned creation for the current node
/// incarnation (from `LocalNodeIdentity`).  Pass `0` for a non-distributed
/// VM or when the node has not yet registered.  For each locally-destined
/// pid field (`to` on SEND/EXIT/LINK/UNLINK/MONITOR_P/MONITOR_P_EXIT),
/// `normalize_inbound_pid(to, local_creation)` is called:
///
/// - `Some(stripped)`: valid pid for the current incarnation; `stripped` has
///   `creation = 0`, safe for process-table lookup.
/// - `None`: stale pid from a previous node incarnation.  Most event types
///   are silently dropped (mirrors OTP's silent drop for a send to an old
///   pid: the process does not exist in this incarnation).  `MONITOR_P` with
///   a stale pid is forwarded to the apply path, which synthesises the
///   correct `noproc` reply -- dropping it here would leave the remote
///   watcher's `monitor/2` hanging.
///
/// # Connection-level recording (Q2)
///
/// Per the design, the dist side STILL records `dist_links` / `dist_monitors`
/// on the `PeerConnection` before pushing the `DistEvent` (the "option (a)"
/// resolution). Only the `ProcessTable` writes move to the scheduler. Callers
/// that need connection-level recording (i.e. `PeerConnection::route_events`)
/// perform that recording before calling this function.
///
/// # Noproc MONITOR_P (Q1)
///
/// `collect_dist_events` pushes `DistEvent::MonitorP` without checking pid
/// liveness (no `ProcessTable` here) -- even for stale pids (see above). The
/// [`apply_events_to_table`] function handles the noproc case by synthesising
/// a `MONITOR_P_EXIT noproc` reply. `Scheduler::apply_dist_events` (layer 7)
/// queues the noproc reply onto `ProcessTable::pending_dist_sends` for the
/// daemon to flush next loop iteration (chunk 3+ wiring).
///
/// # REG_SEND name resolution
///
/// `DistEvent::RegSend` carries the registered name as a raw `String` rather
/// than an `AtomIndex`. Name resolution is split across two phases:
///
/// 1. **Collect (here)**: `atom_table.by_name` is used as a read-only pre-filter
///    before ETF decode. If the name has never been interned locally, it cannot
///    name a live process, so the ETF decode is skipped entirely. This prevents a
///    hostile peer from interning arbitrary atoms from message payloads by sending
///    REG_SEND to non-existent names.
///
/// 2. **Apply** (`apply_events_to_table` / `Scheduler::apply_dist_events`): the
///    full `whereis_name` resolution runs after the event is drained from the
///    inbox. Names that are interned but not currently registered are silently
///    dropped here, matching OTP `dist.c case DOP_REG_SEND` behaviour.
///
/// # Return value
///
/// - `Ok(true)`: at least one `DistEvent` was pushed.
/// - `Ok(false)`: the message was skipped entirely (deferred op, unsupported
///   variant, benign conversion error, or stale-pid drop).
/// - `Err(DistError::AtomCapExceeded)`: the node atom table is at its cap and
///   the peer tried to intern a new atom. The caller must close the peer
///   connection cleanly and emit a `tracing::warn!`.
///
/// OTP reference: `erts/emulator/beam/external.c` `erts_atom_put` -- returns
/// `THE_NON_VALUE` when the table is full; `erts_dist_command/3` tears down
/// the connection on decode failure.
pub fn collect_dist_events(
    msg: &DistMessage,
    atom_table: &Arc<AtomTable>,
    inbox: &DistInboxSender,
    local_node: Option<&ErlAtom>,
    local_creation: u32,
) -> Result<bool, DistError> {
    collect_dist_events_for_recipient(msg, atom_table, inbox, local_node, local_creation, None)
}

/// Collect one wire message while preserving a connection-classified monitor
/// recipient.
///
/// `monitor_route` is consulted only for `MONITOR_P_EXIT`. `PeerConnection`
/// supplies the canonical local reference and its process-or-channel recipient,
/// then retires that entry only after this function successfully pushes the
/// event. Standalone router callers leave it `None` and retain ordinary process
/// delivery.
pub fn collect_dist_events_for_recipient(
    msg: &DistMessage,
    atom_table: &Arc<AtomTable>,
    inbox: &DistInboxSender,
    local_node: Option<&ErlAtom>,
    local_creation: u32,
    monitor_route: Option<(ErlRef, DistMonitorRecipient)>,
) -> Result<bool, DistError> {
    // `DistEvent` pids/refs use `dreamvm_term` wrappers (ADR 0004); `DistMessage`
    // uses `erly_symbols` types directly. `.into()` converts via the From impls
    // in `dreamvm_term::identity`. `normalize_inbound_pid` checks the creation
    // and strips it for the `DistEvent` field.
    match msg {
        // -------------------------------------------------------------------
        // SEND -- deliver a message to a local pid by pid.
        //
        // When `trace_token` is `Some` (opcode `DOP_SEND_TT`, op 12), the
        // raw ETF token is decoded to a DREAM `Term` (a 5-tuple
        // `{Flags, Label, Serial, Sender, LastCnt}`) and forwarded in
        // `DistEvent::Send::trace_token`. The apply path converts it to a
        // `SeqTraceToken` and attaches it to the message envelope.
        //
        // OTP reference: `dist.c case DOP_SEND_TT`: `token = tuple[4]`,
        // then passed to `erts_queue_dist_message`.
        // -------------------------------------------------------------------
        DistMessage::Send {
            to,
            message,
            trace_token,
        } => {
            trace_pg_payload(message, "SEND", to.node().as_str(), to.id());
            let Some(normalized_to) = normalize_inbound_pid(to.clone(), local_creation) else {
                return Ok(false); // stale pid: drop silently
            };
            let token_term = trace_token
                .as_ref()
                .and_then(|t| etf_to_dream(t, atom_table).ok());
            match decode_inbound_payload(message, atom_table, local_node, local_creation)? {
                Some(dream_msg) => {
                    inbox.push(DistEvent::Send {
                        to: normalized_to.into(),
                        msg: transfer_term(dream_msg),
                        trace_token: token_term.map(transfer_term),
                    });
                    Ok(true)
                }
                None => Ok(false),
            }
        }

        // -------------------------------------------------------------------
        // SEND_SENDER -- same delivery path as SEND, sender pid for tracing.
        //
        // When `trace_token` is `Some` (opcode `DOP_SEND_SENDER_TT`, op 23),
        // the token is forwarded exactly as for `DOP_SEND_TT` above.
        //
        // OTP reference: `dist.c case DOP_SEND_SENDER_TT` (op 23): same
        // delivery path as SEND_SENDER, token at `tuple[4]`.
        // -------------------------------------------------------------------
        DistMessage::SendSender {
            to,
            message,
            trace_token,
            ..
        } => {
            trace_pg_payload(message, "SEND_SENDER", to.node().as_str(), to.id());
            let Some(normalized_to) = normalize_inbound_pid(to.clone(), local_creation) else {
                return Ok(false); // stale pid: drop silently
            };
            let token_term = trace_token
                .as_ref()
                .and_then(|t| etf_to_dream(t, atom_table).ok());
            match decode_inbound_payload(message, atom_table, local_node, local_creation)? {
                Some(dream_msg) => {
                    inbox.push(DistEvent::Send {
                        to: normalized_to.into(),
                        msg: transfer_term(dream_msg),
                        trace_token: token_term.map(transfer_term),
                    });
                    Ok(true)
                }
                None => Ok(false),
            }
        }

        // -------------------------------------------------------------------
        // REG_SEND -- deliver a message to a locally-registered name.
        //
        // Name-resolution check BEFORE ETF decode: a registered name that has
        // never been interned in this node's atom table cannot name a live
        // process. Skipping the ETF->DREAM conversion for unknown names
        // prevents a hostile peer from interning arbitrary atoms from the
        // message payload just by targeting non-existent registered names.
        //
        // `atom_table.by_name` is a pure read-only lookup (no interning side
        // effect). If it returns `None`, the name was never seen locally and
        // can never resolve to a pid -- drop the event here.
        //
        // If the name IS in the atom table (could be registered or just
        // previously seen), we proceed with the decode. The apply path
        // (`apply_events_to_table` / `Scheduler::apply_dist_events`) performs
        // the full `whereis_name` resolution and silently drops if the name
        // is not currently registered.
        // -------------------------------------------------------------------
        DistMessage::RegSend {
            to_name,
            message,
            trace_token,
            ..
        } => {
            // Early-exit: unknown name -> cannot resolve -> skip ETF decode.
            if atom_table.by_name(to_name.as_str()).is_none() {
                return Ok(false);
            }
            trace_pg_payload(message, "REG_SEND", to_name.as_str(), 0);
            trace_global_payload(message, to_name.as_str());
            // Decode the trace token when the wire opcode was `DOP_REG_SEND_TT`
            // (op 16, `trace_token` is `Some`).  Mirrors the `DOP_SEND_TT` path.
            //
            // OTP reference: `dist.c case DOP_REG_SEND_TT` (op 16):
            // `token = tuple[5]`, then passed to `erts_queue_dist_message`.
            let token_term = trace_token
                .as_ref()
                .and_then(|t| etf_to_dream(t, atom_table).ok());
            match decode_inbound_payload(message, atom_table, local_node, local_creation) {
                Ok(Some(dream_msg)) => {
                    inbox.push(DistEvent::RegSend {
                        to_name: to_name.as_str().to_owned(),
                        msg: transfer_term(dream_msg),
                        trace_token: token_term.map(transfer_term),
                    });
                    Ok(true)
                }
                Ok(None) => Ok(false),
                Err(e) => {
                    if matches!(e, DistError::AtomCapExceeded { .. }) {
                        return Err(e);
                    }
                    Ok(false)
                }
            }
        }

        // -------------------------------------------------------------------
        // EXIT (link-propagated) -- DOP_EXIT (op 3) / DOP_EXIT_TT (op 13).
        //
        // Exit-reason validation: if the ETF reason cannot be decoded,
        // substitute {error, malformed_reason} rather than silently
        // dropping the exit signal.  A trapping receiver observes the
        // substituted term; a non-trapping receiver exits abnormally --
        // both are better than silently losing a cross-node exit.
        //
        // `trace_token` is `Some` when the erly decoder decoded op 13
        // (`DOP_EXIT_TT`): `{13, From, To, TraceToken, Reason}` (5-tuple).
        // OTP citation: `dist.c:2760-2766` -- `token = tuple[4]`,
        // `reason = tuple[5]` for op 13; `token = NIL` for op 3.
        // -------------------------------------------------------------------
        DistMessage::Exit {
            from,
            to,
            reason,
            trace_token,
        } => {
            let Some(normalized_to) = normalize_inbound_pid(to.clone(), local_creation) else {
                return Ok(false); // stale pid: drop silently
            };
            let reason_term = etf_to_dream(reason, atom_table)
                .unwrap_or_else(|_| malformed_exit_reason_dream_term(atom_table));
            // Convert the raw ETF token to a DREAM Term. A decode failure
            // is silently dropped (the exit signal is delivered without a
            // token), matching OTP's resilience policy for dist messages.
            let token_term = trace_token
                .as_ref()
                .and_then(|t| etf_to_dream(t, atom_table).ok());
            inbox.push(DistEvent::Exit {
                to: normalized_to.into(),
                from: from.clone().into(),
                reason: transfer_term(reason_term),
                link_exit: true,
                trace_token: token_term.map(transfer_term),
            });
            Ok(true)
        }

        // -------------------------------------------------------------------
        // EXIT2 -- direct erlang:exit/2 (not link-propagated).
        // DOP_EXIT2 (op 8) / DOP_EXIT2_TT (op 18).
        // OTP citation: `dist.c:2821-2828` -- `token = tuple[4]`,
        // `reason = tuple[5]` for op 18; `token = NIL` for op 8.
        // -------------------------------------------------------------------
        DistMessage::Exit2 {
            from,
            to,
            reason,
            trace_token,
        } => {
            let Some(normalized_to) = normalize_inbound_pid(to.clone(), local_creation) else {
                return Ok(false); // stale pid: drop silently
            };
            let reason_term = etf_to_dream(reason, atom_table)
                .unwrap_or_else(|_| malformed_exit_reason_dream_term(atom_table));
            let token_term = trace_token
                .as_ref()
                .and_then(|t| etf_to_dream(t, atom_table).ok());
            inbox.push(DistEvent::Exit {
                to: normalized_to.into(),
                from: from.clone().into(),
                reason: transfer_term(reason_term),
                link_exit: false,
                trace_token: token_term.map(transfer_term),
            });
            Ok(true)
        }

        // -------------------------------------------------------------------
        // PAYLOAD_EXIT / PAYLOAD_EXIT2 -- payload variants.
        // These also carry an optional trace token (ops 25 / 27).
        // -------------------------------------------------------------------
        DistMessage::PayloadExit {
            from,
            to,
            reason,
            trace_token,
        } => {
            let Some(normalized_to) = normalize_inbound_pid(to.clone(), local_creation) else {
                return Ok(false); // stale pid: drop silently
            };
            let reason_term = etf_to_dream(reason, atom_table)
                .unwrap_or_else(|_| malformed_exit_reason_dream_term(atom_table));
            let token_term = trace_token
                .as_ref()
                .and_then(|t| etf_to_dream(t, atom_table).ok());
            inbox.push(DistEvent::Exit {
                to: normalized_to.into(),
                from: from.clone().into(),
                reason: transfer_term(reason_term),
                link_exit: true,
                trace_token: token_term.map(transfer_term),
            });
            Ok(true)
        }

        DistMessage::PayloadExit2 {
            from,
            to,
            reason,
            trace_token,
        } => {
            let Some(normalized_to) = normalize_inbound_pid(to.clone(), local_creation) else {
                return Ok(false); // stale pid: drop silently
            };
            let reason_term = etf_to_dream(reason, atom_table)
                .unwrap_or_else(|_| malformed_exit_reason_dream_term(atom_table));
            let token_term = trace_token
                .as_ref()
                .and_then(|t| etf_to_dream(t, atom_table).ok());
            inbox.push(DistEvent::Exit {
                to: normalized_to.into(),
                from: from.clone().into(),
                reason: transfer_term(reason_term),
                link_exit: false,
                trace_token: token_term.map(transfer_term),
            });
            Ok(true)
        }

        // -------------------------------------------------------------------
        // LINK -- remote process establishes a link to a local one.
        // -------------------------------------------------------------------
        DistMessage::Link { from, to } => {
            let Some(normalized_to) = normalize_inbound_pid(to.clone(), local_creation) else {
                return Ok(false); // stale pid: drop silently
            };
            inbox.push(DistEvent::Link {
                to: normalized_to.into(),
                from: from.clone().into(),
            });
            Ok(true)
        }

        // -------------------------------------------------------------------
        // MONITOR_P (pid target) -- remote process monitors a local one.
        // Name-targeted monitors are forwarded as MonitorPName for the
        // scheduler to resolve (collect_dist_events has no ProcessTable).
        // -------------------------------------------------------------------
        DistMessage::MonitorP { from, to, ref_ } => match to {
            MonitorTarget::Pid(target_pid) => {
                // Stale pids are forwarded with creation=0 so the apply path
                // synthesises the correct `noproc` reply. Dropping here would
                // leave the remote watcher's monitor/2 call hanging forever.
                let normalized_to = normalize_inbound_pid(target_pid.clone(), local_creation)
                    .unwrap_or_else(|| strip_creation(target_pid.clone()));
                inbox.push(DistEvent::MonitorP {
                    to: normalized_to.into(),
                    ref_: ref_.clone().into(),
                    by: from.clone().into(),
                });
                Ok(true)
            }
            MonitorTarget::Name(name) => {
                // The collect path has no ProcessTable; pass the name
                // through as MonitorPName for the scheduler's drain.
                //
                // OTP: dist.c:2375-2378 -- `erts_whereis_name_to_id`
                // resolves the atom; if undefined or a port, the noproc
                // reply is sent immediately.
                inbox.push(DistEvent::MonitorPName {
                    name: name.as_str().to_owned(),
                    ref_: ref_.clone().into(),
                    by: from.clone().into(),
                });
                Ok(true)
            }
        },

        // -------------------------------------------------------------------
        // DEMONITOR_P (pid target) -- remote process removes a monitor.
        // -------------------------------------------------------------------
        DistMessage::DemonitorP { to, ref_, .. } => match to {
            MonitorTarget::Pid(watched) => {
                // Use strip_creation here: a stale DEMONITOR_P for a pid we
                // no longer own is a no-op at apply time (the process is not
                // found), which is correct. Rejecting it here would leave a
                // stale monitors_in entry on the apply side if the process
                // happened to be re-spawned with the same id+serial.
                inbox.push(DistEvent::DemonitorP {
                    to: strip_creation(watched.clone()).into(),
                    // Normalize the wire ref to the creation-0 `monitors_in` key
                    // shape; a bounced-back monitor ref carries the EPMD creation.
                    ref_: normalize_inbound_ref(ref_.clone(), local_node, local_creation).into(),
                });
                Ok(true)
            }
            MonitorTarget::Name(name) => {
                // The collect path has no ProcessTable; pass the name through as
                // DemonitorPName for the scheduler's drain to resolve + remove.
                //
                // OTP: dist.c:2440-2456 -- `is_atom(watched)` looks up the
                // name-keyed monitor by ref and deletes it.
                inbox.push(DistEvent::DemonitorPName {
                    name: name.as_str().to_owned(),
                    ref_: normalize_inbound_ref(ref_.clone(), local_node, local_creation).into(),
                });
                Ok(true)
            }
        },

        // -------------------------------------------------------------------
        // MONITOR_P_EXIT -- a monitored remote process exited.
        // -------------------------------------------------------------------
        DistMessage::MonitorPExit {
            from,
            to,
            ref_,
            reason,
        } => {
            let from = match from {
                MonitorTarget::Pid(p) => DistMonitorObject::Pid(p.clone().into()),
                MonitorTarget::Name(name) => DistMonitorObject::Name(name.as_str().to_owned()),
            };
            let Some(normalized_to) = normalize_inbound_pid(to.clone(), local_creation) else {
                return Ok(false); // stale pid: watcher is on a previous incarnation, drop
            };
            match decode_inbound_payload(reason, atom_table, local_node, local_creation) {
                Ok(Some(reason_term)) => {
                    inbox.push(DistEvent::MonitorPExit {
                        recipient: monitor_route
                            .as_ref()
                            .map(|(_, recipient)| recipient.clone())
                            .unwrap_or_else(|| DistMonitorRecipient::Process(normalized_to.into())),
                        // The monitor ref is DREAM's own (this-node): stamped to
                        // the live creation on the outbound `MONITOR_P` and echoed
                        // back here by the peer. Strip it to the creation-0
                        // `monitors_out` key shape so the watcher's `Signal::Down`
                        // matches the ref it holds from `monitor/2`. Without this
                        // the inbound cross-node DOWN misses and is silently
                        // dropped -- the demonitor divergence this fix closes.
                        ref_: monitor_route
                            .as_ref()
                            .map(|(canonical_ref, _)| canonical_ref.clone())
                            .unwrap_or_else(|| {
                                normalize_inbound_ref(ref_.clone(), local_node, local_creation)
                            })
                            .into(),
                        from,
                        reason: transfer_term(reason_term),
                    });
                    Ok(true)
                }
                Ok(None) => Ok(false),
                Err(e) => {
                    if matches!(e, DistError::AtomCapExceeded { .. }) {
                        return Err(e);
                    }
                    Ok(false)
                }
            }
        }

        // -------------------------------------------------------------------
        // PAYLOAD_MONITOR_P_EXIT -- payload variant of MONITOR_P_EXIT.
        // -------------------------------------------------------------------
        DistMessage::PayloadMonitorPExit {
            from,
            to,
            ref_,
            reason,
        } => {
            let from = match from {
                MonitorTarget::Pid(p) => DistMonitorObject::Pid(p.clone().into()),
                MonitorTarget::Name(name) => DistMonitorObject::Name(name.as_str().to_owned()),
            };
            let Some(normalized_to) = normalize_inbound_pid(to.clone(), local_creation) else {
                return Ok(false); // stale pid: watcher is on a previous incarnation, drop
            };
            match decode_inbound_payload(reason, atom_table, local_node, local_creation) {
                Ok(Some(reason_term)) => {
                    inbox.push(DistEvent::MonitorPExit {
                        recipient: monitor_route
                            .as_ref()
                            .map(|(_, recipient)| recipient.clone())
                            .unwrap_or_else(|| DistMonitorRecipient::Process(normalized_to.into())),
                        // The monitor ref is DREAM's own (this-node): stamped to
                        // the live creation on the outbound `MONITOR_P` and echoed
                        // back here by the peer. Strip it to the creation-0
                        // `monitors_out` key shape so the watcher's `Signal::Down`
                        // matches the ref it holds from `monitor/2`. Without this
                        // the inbound cross-node DOWN misses and is silently
                        // dropped -- the demonitor divergence this fix closes.
                        ref_: monitor_route
                            .as_ref()
                            .map(|(canonical_ref, _)| canonical_ref.clone())
                            .unwrap_or_else(|| {
                                normalize_inbound_ref(ref_.clone(), local_node, local_creation)
                            })
                            .into(),
                        from,
                        reason: transfer_term(reason_term),
                    });
                    Ok(true)
                }
                Ok(None) => Ok(false),
                Err(e) => {
                    if matches!(e, DistError::AtomCapExceeded { .. }) {
                        return Err(e);
                    }
                    Ok(false)
                }
            }
        }

        // -------------------------------------------------------------------
        // UNLINK_ID -- OTP-23 unlink protocol.
        // -------------------------------------------------------------------
        DistMessage::UnlinkId { id, from, to } => {
            let Some(normalized_to) = normalize_inbound_pid(to.clone(), local_creation) else {
                return Ok(false); // stale pid: drop silently
            };
            inbox.push(DistEvent::Unlink {
                to: normalized_to.into(),
                from: from.clone().into(),
                id: *id,
            });
            Ok(true)
        }

        // -------------------------------------------------------------------
        // UNLINK_ID_ACK (op 36) -- the peer acknowledges a local-initiated
        // unlink. `to` is OUR local initiator; the drain clears the link iff
        // the id matches the pending `links_unlinking` entry.
        //
        // OTP: `dist.c case DOP_UNLINK_ID_ACK` -> `erts_proc_sig_send_unlink_ack`
        // -> initiator removal at `erl_proc_sig_queue.c:6752`.
        // -------------------------------------------------------------------
        DistMessage::UnlinkIdAck { id, from, to } => {
            let Some(normalized_to) = normalize_inbound_pid(to.clone(), local_creation) else {
                return Ok(false); // stale pid: drop silently
            };
            inbox.push(DistEvent::UnlinkAck {
                to: normalized_to.into(),
                from: from.clone().into(),
                id: *id,
            });
            Ok(true)
        }

        // -------------------------------------------------------------------
        // GROUP_LEADER (op 7) -- update a process's group leader.
        //
        // Wire shape: {7, LeaderPid, MemberPid}.
        // OTP dist.c:2871-2882: `from = tuple[2]` is the leader,
        // `to = tuple[3]` is the member process.
        // -------------------------------------------------------------------
        DistMessage::GroupLeader { from, to } => {
            let Some(normalized_to) = normalize_inbound_pid(to.clone(), local_creation) else {
                return Ok(false); // stale pid: drop silently
            };
            inbox.push(DistEvent::SetGroupLeader {
                to: normalized_to.into(),
                leader: from.clone().into(),
            });
            Ok(true)
        }

        // -------------------------------------------------------------------
        // ALIAS_SEND (op 33 / 33+TT op 34) -- send to a process alias.
        //
        // OTP 24+ alias delivery: the sender ships a message to an alias
        // `ErlRef` (created by `erlang:alias/1` or `monitor/3` with the
        // `{alias,...}` option). The local `ProcessTable::alias_table` maps
        // the ref to the owning pid. If the alias has been deregistered the
        // message is silently dropped at apply time.
        //
        // OTP citation: `dist.c:2555-2576` (receive handler).
        // -------------------------------------------------------------------
        DistMessage::AliasSend { alias, message, .. } => {
            match decode_inbound_payload(message, atom_table, local_node, local_creation) {
                Ok(Some(dream_msg)) => {
                    inbox.push(DistEvent::AliasSend {
                        // Normalize the wire alias ref to the creation-0 key the
                        // alias was registered under in `alias_table`.
                        alias: normalize_inbound_ref(alias.clone(), local_node, local_creation)
                            .into(),
                        msg: transfer_term(dream_msg),
                        // Legacy DOP_ALIAS_SEND (op 33/34) has no priority form on
                        // the wire: always ordinary. A priority alias-send arrives
                        // as DOP_ALTACT_SIG_SEND (op 37) instead.
                        priority: false,
                    });
                    Ok(true)
                }
                Ok(None) => Ok(false),
                Err(e) => {
                    if matches!(e, DistError::AtomCapExceeded { .. }) {
                        return Err(e);
                    }
                    Ok(false)
                }
            }
        }

        // -------------------------------------------------------------------
        // SPAWN_REQUEST (op 29/30) -- a remote node requests a local spawn.
        //
        // Convert the ETF arg list to a DREAM Term and push a
        // DistEvent::SpawnRequest for the scheduler to apply (spawn the
        // process and send DOP_SPAWN_REPLY back).
        //
        // OTP citation: `dist.c:2791-2900`.
        // -------------------------------------------------------------------
        DistMessage::SpawnRequest {
            request_id,
            from,
            group_leader,
            module,
            function,
            arity,
            arg_list,
            options,
            ..
        } => {
            // Convert the ETF arg list to a DREAM Term, normalizing every
            // this-node pid / port / ref nested in the args back to creation 0
            // (the same decode-boundary treatment SEND / REG_SEND payloads get).
            // A this-node pid the caller round-tripped through this node -- e.g.
            // `erpc:call(N, M, F, [SelfPidThatCameFromN])` -- arrives here bearing
            // the live EPMD creation the outbound encoder stamped; without this
            // the spawned worker's later `Pid ! Msg` / link / monitor against it
            // would miss the creation-0 process-table key and silently drop. See
            // `normalize_inbound_payload` (the RegSend/rex path shares this).
            match decode_inbound_payload(arg_list, atom_table, local_node, local_creation) {
                Ok(Some(args_term)) => {
                    let link = options.iter().any(|o| matches!(o, SpawnOption::Link));
                    let monitor = options.iter().any(|o| matches!(o, SpawnOption::Monitor));
                    inbox.push(DistEvent::SpawnRequest {
                        request_id: request_id.clone().into(),
                        from: from.clone().into(),
                        group_leader: group_leader.clone().into(),
                        module: module.as_str().to_owned(),
                        function: function.as_str().to_owned(),
                        arity: *arity,
                        args: transfer_term(args_term),
                        link,
                        monitor,
                    });
                    Ok(true)
                }
                Ok(None) => Ok(false),
                Err(e) => {
                    if matches!(e, DistError::AtomCapExceeded { .. }) {
                        return Err(e);
                    }
                    Ok(false)
                }
            }
        }

        // -------------------------------------------------------------------
        // SPAWN_REPLY (op 31/32) -- the remote node completed a spawn we
        // requested. Deliver {spawn_reply, Ref, ok, Pid} or
        // {spawn_reply, Ref, error, Reason} to the waiting caller.
        //
        // OTP citation: `dist.c` spawn-reply receive path.
        // -------------------------------------------------------------------
        DistMessage::SpawnReply {
            request_id,
            to,
            result,
            flags,
            ..
        } => {
            let Some(normalized_to) = normalize_inbound_pid(to.clone(), local_creation) else {
                return Ok(false); // stale pid: drop silently
            };
            let link = flags.link_setup;
            let monitor = flags.monitor_setup;
            match result {
                SpawnResult::Spawned(pid) => {
                    inbox.push(DistEvent::SpawnReply {
                        to: normalized_to.into(),
                        request_id: normalize_inbound_ref(
                            request_id.clone(),
                            local_node,
                            local_creation,
                        )
                        .into(),
                        ok: true,
                        pid: pid.clone().into(),
                        error_reason: String::new(),
                        link,
                        monitor,
                    });
                    Ok(true)
                }
                SpawnResult::Error(reason_atom) => {
                    // Use a zero pid as the error-case pid (not meaningful).
                    let to_clone = normalized_to.clone();
                    inbox.push(DistEvent::SpawnReply {
                        to: normalized_to.into(),
                        request_id: normalize_inbound_ref(
                            request_id.clone(),
                            local_node,
                            local_creation,
                        )
                        .into(),
                        ok: false,
                        pid: to_clone.into(),
                        error_reason: reason_atom.as_str().to_owned(),
                        link: false,
                        monitor: false,
                    });
                    Ok(true)
                }
                // SpawnResult is #[non_exhaustive]; future variants are unknown.
                _ => Ok(false),
            }
        }

        // -------------------------------------------------------------------
        // ALTACT_SIG_SEND (op 37, OTP 28+, DFLAG_ALTACT_SIG).
        //
        // Unified signal that OTP 28+ uses in place of ALIAS_SEND, priority
        // sends, and some exits when DFLAG_ALTACT_SIG is negotiated.  Wire
        // shape: {37, Flags, From, To[, Token]} + payload.
        //
        // Decompose into existing DistEvent variants:
        //
        //   is_exit=false, Pid    -> DistEvent::Send  (same path as DOP_SEND)
        //   is_exit=false, Name   -> DistEvent::RegSend (same path as DOP_REG_SEND)
        //   is_exit=false, Alias  -> DistEvent::AliasSend (same path as DOP_ALIAS_SEND)
        //   is_exit=true,  Pid    -> DistEvent::Exit { link_exit: false } (EXIT2 semantics:
        //                            direct erlang:exit/2, not link-propagated)
        //   is_exit=true,  Name   -> resolve + DistEvent::Exit (same exit semantics)
        //   is_exit=true,  Alias  -> silently drop: no alias-exit in DREAM's
        //                            ProcessTable (alias resolution requires the
        //                            apply path which has no exit-via-alias arm).
        //
        // OTP encode side: dist.c:1646 (emit), dist.h:182 (op 37),
        // dist.h:188-192 (flag bits PRIO/TOKEN/ALIAS/NAME/EXIT).
        // OTP decode side: dist.c:2579.
        // -------------------------------------------------------------------
        DistMessage::AltactSigSend {
            from,
            to,
            is_exit,
            prio,
            payload,
            trace_token: altact_trace_token,
            ..
        } => {
            match (is_exit, to) {
                // ---- message signals (is_exit = false) --------------------
                (false, AltactTarget::Pid(pid)) => {
                    let Some(normalized_to) = normalize_inbound_pid(pid.clone(), local_creation)
                    else {
                        return Ok(false); // stale pid: drop silently
                    };
                    // AltactSigSend carries a token in `trace_token` when
                    // `ERTS_DOP_ALTACT_SIG_FLG_TOKEN` (0x02) is set. Decode it
                    // and forward in `DistEvent::Send::trace_token`.
                    let token_term = altact_trace_token
                        .as_ref()
                        .and_then(|t| etf_to_dream(t, atom_table).ok());
                    match decode_inbound_payload(payload, atom_table, local_node, local_creation)? {
                        Some(dream_msg) => {
                            inbox.push(DistEvent::Send {
                                to: normalized_to.into(),
                                msg: transfer_term(dream_msg),
                                trace_token: token_term.map(transfer_term),
                            });
                            Ok(true)
                        }
                        None => Ok(false),
                    }
                }
                (false, AltactTarget::Name(name)) => {
                    // Name pre-filter: skip ETF decode for unknown names (same
                    // rationale as DOP_REG_SEND -- avoids atom interning from
                    // hostile payloads).
                    if atom_table.by_name(name.as_str()).is_none() {
                        return Ok(false);
                    }
                    // Forward the token when `ERTS_DOP_ALTACT_SIG_FLG_TOKEN` (0x02)
                    // was set -- same pattern as the `DOP_REG_SEND_TT` path above.
                    let token_term = altact_trace_token
                        .as_ref()
                        .and_then(|t| etf_to_dream(t, atom_table).ok());
                    match decode_inbound_payload(payload, atom_table, local_node, local_creation)? {
                        Some(dream_msg) => {
                            inbox.push(DistEvent::RegSend {
                                to_name: name.as_str().to_owned(),
                                msg: transfer_term(dream_msg),
                                trace_token: token_term.map(transfer_term),
                            });
                            Ok(true)
                        }
                        None => Ok(false),
                    }
                }
                (false, AltactTarget::Alias(alias)) => {
                    // Alias-targeted message: same as DOP_ALIAS_SEND, but the
                    // op-37 wire form can carry the EEP-76 priority flag
                    // (`ERTS_DOP_ALTACT_SIG_FLG_PRIO`). Forward it; the apply site
                    // only honours it when the resolved alias is itself an active
                    // priority alias (OTP's receiver-side `prio &
                    // ERTS_ML_FLG_PRIO_ALIAS` gate).
                    match decode_inbound_payload(payload, atom_table, local_node, local_creation)? {
                        Some(dream_msg) => {
                            inbox.push(DistEvent::AliasSend {
                                alias: normalize_inbound_ref(
                                    alias.clone(),
                                    local_node,
                                    local_creation,
                                )
                                .into(),
                                msg: transfer_term(dream_msg),
                                priority: *prio,
                            });
                            Ok(true)
                        }
                        None => Ok(false),
                    }
                }

                // ---- exit signals (is_exit = true) ------------------------
                // EXIT semantics: ALTACT_SIG_SEND exit is a direct exit/2
                // signal (not link-propagated), matching EXIT2 semantics.
                // OTP: dist.c:2628 -- `erts_proc_sig_send_dist_exit`.
                (true, AltactTarget::Pid(pid)) => {
                    let Some(normalized_to) = normalize_inbound_pid(pid.clone(), local_creation)
                    else {
                        return Ok(false); // stale pid: drop silently
                    };
                    let reason_term = etf_to_dream(payload, atom_table)
                        .unwrap_or_else(|_| malformed_exit_reason_dream_term(atom_table));
                    inbox.push(DistEvent::Exit {
                        to: normalized_to.into(),
                        from: from.clone().into(),
                        reason: transfer_term(reason_term),
                        link_exit: false, // EXIT2 semantics: direct, not link-propagated
                        trace_token: None,
                    });
                    Ok(true)
                }
                // Name-targeted exit: the collect path has no ProcessTable, so
                // it cannot resolve the name. Push DistEvent::RegExit; the
                // scheduler drain resolves `name` via whereis and pushes the
                // exit (or drops if the name names no live local pid -- OTP
                // drops, no noproc reply). EXIT2 semantics (not link-propagated).
                //
                // OTP: dist.c:2654-2683 (NAME flag -> whereis; drop if not an
                // internal pid; EXIT flag -> erts_proc_sig_send_dist_exit).
                (true, AltactTarget::Name(name)) => {
                    let reason_term = etf_to_dream(payload, atom_table)
                        .unwrap_or_else(|_| malformed_exit_reason_dream_term(atom_table));
                    inbox.push(DistEvent::RegExit {
                        name: name.as_str().to_owned(),
                        from: from.clone().into(),
                        reason: transfer_term(reason_term),
                    });
                    Ok(true)
                }
                // Alias-targeted exit: carry the alias ref through as
                // DistEvent::AliasExit; the scheduler drain resolves it in the
                // alias_table to the owning pid and pushes the exit (or no-op if
                // the alias is deregistered). EXIT2 semantics.
                //
                // OTP: dist.c:2649-2683 (ALIAS flag keeps `to` a ref; EXIT flag
                // -> erts_proc_sig_send_dist_exit resolves the alias owner).
                (true, AltactTarget::Alias(alias)) => {
                    let reason_term = etf_to_dream(payload, atom_table)
                        .unwrap_or_else(|_| malformed_exit_reason_dream_term(atom_table));
                    inbox.push(DistEvent::AliasExit {
                        alias: normalize_inbound_ref(alias.clone(), local_node, local_creation)
                            .into(),
                        from: from.clone().into(),
                        reason: transfer_term(reason_term),
                        priority: *prio,
                    });
                    Ok(true)
                }
                // Future AltactTarget variant (the enum is #[non_exhaustive]):
                // silently drop until DREAM learns to route it.
                _ => Ok(false),
            }
        }

        // All other variants are skipped (deferred or no-op at this version).
        _ => Ok(false),
    }
}

// ---------------------------------------------------------------------------
// apply_events_to_table -- apply a batch of DistEvents to ProcessTable
// ---------------------------------------------------------------------------

/// Outcome of applying a batch of [`DistEvent`]s to the local `ProcessTable`.
///
/// Carries both the wire-level reply messages that must be flushed back over
/// the connection AND a count of events that produced an observable effect.
/// The count is what callers add to the `routed` metric so it mirrors the
/// legacy `route_message` accounting (only delivered / signal-pushed /
/// reply-only / monitor-removed outcomes count; silent drops do not).
#[derive(Debug, Default)]
pub struct ApplyOutcome {
    /// Reply messages that must be sent back to the peer on the same
    /// connection (`UNLINK_ID_ACK`, `MONITOR_P_EXIT noproc`).
    pub replies: Vec<DistMessage>,
    /// Number of events that produced an observable effect (signal push,
    /// mailbox delivery, monitor-table mutation, or reply generated). Events
    /// that were silently dropped (dead pid, unregistered name) are not
    /// counted.
    pub delivered: usize,
    /// `(local_child, remote_parent)` link pairs established by a
    /// `SPAWN_REQUEST` carrying the link option. The caller inserts each into
    /// the peer connection's `dist_links` so the reverse `DOP_EXIT` fires when
    /// the local child exits (the process table has no handle to the
    /// per-connection table). OTP analogue: `erts_link_dist_insert` on the
    /// child's `ERTS_LNK_TYPE_DIST_PROC` link (`erl_process.c:13065`).
    pub spawn_links: Vec<(erly_symbols::Pid, erly_symbols::Pid)>,
    /// `(spawn_ref, local_child, remote_watcher)` monitor triples established
    /// by a `SPAWN_REQUEST` carrying the monitor option. The caller inserts
    /// each into the peer connection's `dist_monitors` so the reverse
    /// `DOP_MONITOR_P_EXIT` fires when the local child exits
    /// (`PeerConnection::notify_local_exit` drains `dist_monitors`). Parallel
    /// to `spawn_links`. OTP analogue: `erts_monitor_dist_insert` on the
    /// child's `ERTS_MON_TYPE_DIST_PROC` monitor (`erl_process.c:13077`).
    pub spawn_monitors: Vec<(erly_symbols::Ref, erly_symbols::Pid, erly_symbols::Pid)>,
    /// Registered-name monitors resolved by the compatibility router. The
    /// caller binds each ref to the selected process in its peer connection;
    /// later demonitor operations remain tied to that process even if the name
    /// is unregistered or registered to somebody else.
    pub name_monitor_binds: Vec<(String, erly_symbols::Ref, erly_symbols::Pid)>,
    /// Initiator-side connection work confirmed by a `SPAWN_REPLY`.
    ///
    /// `apply_events_to_table` owns process state but has no connection handle,
    /// so its direct caller must execute these actions on the peer that supplied
    /// the reply. The scheduler-facing event path queues the equivalent process
    /// intents instead.
    pub spawn_reply_actions: Vec<DistSpawnReplyAction>,
}

/// Connection work produced while applying an initiator-side spawn reply.
#[derive(Debug)]
pub enum DistSpawnReplyAction {
    /// Tear down a monitor confirmed after its requester abandoned or exited.
    Demonitor(PendingDistDemonitor),
    /// Bind or reject a link confirmed by the reply.
    Link(PendingDistSpawnLink),
}

/// Apply a batch of [`DistEvent`]s to the local `ProcessTable`.
///
/// This is the receiving half of `collect_dist_events`: it performs the
/// `ProcessTable` mutations that `route_message` used to do inline, now driven
/// by the `DistEvent` enum rather than the raw `DistMessage`.
///
/// # Return value
///
/// Returns an [`ApplyOutcome`] carrying:
///
/// - `replies`: the list of reply messages that must be sent back to the peer
///   on the same connection:
///   - `DistMessage::MonitorPExit { reason: noproc }` when a `MonitorP` event
///     finds the target pid absent (OTP `dist.c:2379-2412`).
///   - `DistMessage::UnlinkIdAck` for `Unlink` events with a non-zero `id`
///     (OTP `erl_proc_sig_queue.c:2753`).
/// - `delivered`: count of events that produced an observable effect (a
///   mailbox delivery, signal push, monitor-table mutation, or reply). Events
///   that were silently dropped (e.g. `Send` to a dead pid, `RegSend` to an
///   unregistered name) do NOT contribute. This is what `route_events` adds
///   to its `routed` metric so the metric mirrors the legacy `route_message`
///   accounting (which only counted delivered / signal-pushed / reply-only).
/// - `spawn_reply_actions`: connection work confirmed by an initiator-side
///   distributed-spawn reply. Actions preserve monitor-cleanup-before-link-exit
///   ordering for late successful replies.
///
/// The caller is responsible for flushing replies and executing connection
/// actions. [`crate::PeerConnection::route_events`] does both automatically.
///
/// # Layer note
///
/// This function lives in `dreamvm-distribution` (layer 8) because it needs
/// both `ProcessTable` (layer 6) and `DistMessage` (from `erly-erldist-tokio`).
/// `Scheduler::apply_dist_events` (layer 7) performs the equivalent mutations
/// without generating wire-level reply messages -- that is the chunk-3+ path
/// where the scheduler drives the inbox at slot entry.
pub fn apply_events_to_table(
    events: Vec<DistEvent>,
    table: &mut ProcessTable,
    atom_table: &Arc<AtomTable>,
) -> ApplyOutcome {
    // Invariant: all `ErlPid` fields in `DistEvent`s have been creation-stripped
    // at collect time by `collect_dist_events`. Do NOT call `strip_creation` here
    // -- doing so would be a double-strip and obscures where the strip contract lives.
    // The SEND arm serves as the reference: it calls `.inner()` directly, no strip.
    //
    // `DistEvent` pids/refs use `dreamvm_term` wrappers; `ProcessTable`
    // and `Signal` types use `erly_symbols` types directly (ErlPid / ErlRef).
    // `.into_inner()` / `.inner()` unwrap the wrappers for table lookups and
    // signal construction.
    let mut outcome = ApplyOutcome::default();
    for event in events {
        match event {
            DistEvent::Send {
                to,
                msg,
                trace_token,
            } => {
                // `deliver_external_with_token` takes `&erly_symbols::Pid`. Returns true
                // when the pid is live -- false is a silent drop (dead pid),
                // which legacy `route_message` reported as `Dropped` and did
                // NOT count as routed.
                //
                // Inbound `DOP_SEND` (op 2) / `DOP_SEND_TT` (op 12) is a USER
                // message: `deliver_external_user` classifies the receiver's token
                // action by `trace_token`. `Some` (a `_TT` 5-tuple) INSTALLs; `None`
                // (non-`_TT`) RESETS -- OTP queues a tokenless inbound send with a
                // `NIL` token (`dist.c:2493`), so a token-holding receiver resets to
                // `[]` on receive, never PRESERVES (the #96a residual).
                if table.deliver_external_user(
                    to.inner(),
                    msg.into_term(),
                    trace_token.map(OffHeapTerm::into_term),
                ) {
                    outcome.delivered += 1;
                }
            }

            DistEvent::RegSend {
                to_name,
                msg,
                trace_token,
            } => {
                // Resolve the registered name. `by_name` is a pure lookup (no
                // interning side effect); a name the local node has never seen
                // cannot name a live process, so drop silently.
                let Some(name_idx) = atom_table.by_name(&to_name) else {
                    continue;
                };
                let Some(RegName::Pid(target)) = table.whereis_name(&name_idx) else {
                    continue;
                };
                // `target` is `erly_symbols::Pid` (from `RegName::Pid`).
                //
                // Inbound `DOP_REG_SEND` (op 6) / `DOP_REG_SEND_TT` (op 16) is a
                // USER message: `deliver_external_user` INSTALLs the `_TT` token and
                // RESETS on the tokenless (`NIL`) plain send -- the receiver never
                // PRESERVES for a user message (#96a; OTP `dist.c case DOP_REG_SEND`).
                if table.deliver_external_user(
                    &target,
                    msg.into_term(),
                    trace_token.map(OffHeapTerm::into_term),
                ) {
                    outcome.delivered += 1;
                }
            }

            DistEvent::Exit {
                to,
                from,
                reason: reason_term,
                link_exit,
                trace_token,
            } => {
                // Exit-to trace: dist-inbound leg, fires before the signal
                // is pushed onto the local target. `registered_name` takes
                // `&erly_symbols::Pid`. Enable with:
                //   DREAM_LOG=dreamvm_distribution::exit_to=trace \
                //   DREAMVM_TRACE_EXIT_TO=<registered-name>
                if tracing::enabled!(
                    target: "dreamvm_distribution::exit_to",
                    tracing::Level::TRACE
                ) && let Ok(target_name) = std::env::var("DREAMVM_TRACE_EXIT_TO")
                {
                    let to_label = table
                        .registered_name(to.inner())
                        .map(|atom| atom.as_str().to_string());
                    if to_label.as_deref() == Some(target_name.as_str()) {
                        let via = if link_exit {
                            "dist-link-prop"
                        } else {
                            "dist-exit/2"
                        };
                        tracing::trace!(
                            target: "dreamvm_distribution::exit_to",
                            from = ?from,
                            to = ?to,
                            to_name = %target_name,
                            reason = ?reason_term,
                            link_exit,
                            via,
                            "exit_to",
                        );
                    }
                }
                let exit_reason = term_to_exit_reason(reason_term.into_term());
                // Decode the raw trace token Term to a SeqTraceToken. A decode
                // failure silently drops the token (exit still delivered),
                // matching OTP's resilience policy.
                let decoded_token = trace_token
                    .as_ref()
                    .and_then(|term| SeqTraceToken::try_from_dist_term(term.as_term()));
                // `Signal::Exit.from` is `dreamvm_term::Pid` -- `from` is already that.
                let signal = Signal::Exit {
                    from,
                    reason: exit_reason,
                    link_exit,
                    normal_kills: false,
                    trace_token: decoded_token,
                    // A plain dist EXIT/EXIT2 is never priority: OTP reads the
                    // prio bit only for the alias-exit (AliasExit) and link-exit
                    // branches, and a link-exit re-derives priority at the
                    // receiver.
                    priority: false,
                };
                // Already stripped at collect time; unwrap wrapper only.
                let key = to.into_inner();
                if let Some(proc) = table.get_mut(&key) {
                    proc.push_signal(signal);
                    table.pending_wakeups.push(key);
                    outcome.delivered += 1;
                }
            }

            DistEvent::Link { to, from } => {
                // `Signal::Link.from` is `dreamvm_term::Pid`.
                let signal = Signal::Link { from: from.clone() };
                // Already stripped at collect time; unwrap wrapper only.
                let key = to.into_inner();
                if let Some(proc) = table.get_mut(&key) {
                    proc.push_signal(signal);
                    table.pending_wakeups.push(key);
                    outcome.delivered += 1;
                } else {
                    table.pending_dist_relationship_noprocs.push(
                        PendingDistRelationshipNoproc::Link {
                            local: key,
                            remote: from.into_inner(),
                        },
                    );
                    outcome.delivered += 1;
                }
            }

            DistEvent::MonitorP { to, ref_, by } => {
                // `Signal::Monitor.ref_id` is `erly_symbols::Ref`; `ref_` is `dreamvm_term::Ref`.
                let signal = Signal::Monitor {
                    ref_id: ref_.clone().into_inner(),
                    by: by.clone(),
                };
                // Already stripped at collect time; unwrap wrapper only.
                let key = to.clone().into_inner();
                if let Some(proc) = table.get_mut(&key) {
                    proc.push_signal(signal);
                    table.pending_wakeups.push(key);
                    outcome.delivered += 1;
                } else {
                    // Target absent: synthesise noproc reply per OTP
                    // dist.c:2379-2412. `DistMessage.to` and `from` are
                    // `erly_symbols::Pid`; unwrap the `dreamvm_term` wrappers.
                    let noproc = erly_etf::Term::Atom(
                        erly_symbols::Atom::from_utf8(b"noproc").expect("noproc is a valid atom"),
                    );
                    outcome.replies.push(DistMessage::MonitorPExit {
                        from: MonitorTarget::Pid(to.into_inner()),
                        to: by.into_inner(),
                        ref_: ref_.into_inner(),
                        reason: noproc,
                    });
                    // Reply IS the observable effect (mirrors legacy
                    // `RouteOutcome::ReplyOnly` which counted as routed).
                    outcome.delivered += 1;
                }
            }

            DistEvent::DemonitorP { to, ref_ } => {
                // Already stripped at collect time; unwrap wrapper only.
                let key = to.into_inner();
                if let Some(proc) = table.get_mut(&key) {
                    // `monitors_in` keyed by `erly_symbols::Ref`.
                    proc.rare_opt_mut()
                        .map(|r| r.monitors_in.remove(ref_.inner()));
                    // Mirrors legacy `RouteOutcome::MonitorRemoved` which
                    // counted as routed.
                    outcome.delivered += 1;
                }
                // Target gone: no-op (OTP semantics).
            }

            DistEvent::MonitorPExit {
                recipient,
                ref_,
                from,
                reason,
            } => {
                let DistMonitorRecipient::Process(to) = recipient else {
                    // Off-VM completions are consumed by the scheduler-facing
                    // persistent-inbox path. This compatibility apply helper
                    // has only a ProcessTable and therefore no channel owner.
                    continue;
                };
                // Already stripped at collect time; unwrap wrapper only.
                let key = to.clone().into_inner();
                if let Some(proc) = table.get_mut(&key) {
                    let object = match from {
                        DistMonitorObject::Pid(pid) => MonitorObject::Pid(pid),
                        DistMonitorObject::Name(_) => {
                            let Some((name, node)) = proc
                                .rare_opt()
                                .and_then(|rare| rare.name_monitors_out.get(ref_.inner()))
                                .cloned()
                            else {
                                continue;
                            };
                            MonitorObject::Name { name, node }
                        }
                    };
                    let signal = Signal::Down {
                        ref_id: ref_.into_inner(),
                        object,
                        reason: reason.into_term(),
                    };
                    proc.push_signal(signal);
                    table.pending_wakeups.push(key);
                    outcome.delivered += 1;
                }
            }

            DistEvent::Unlink { to, from, id } => {
                // `Signal::Unlink.from` is `dreamvm_term::Pid`.
                // Pass the distribution id so the drain loop replies correctly.
                let signal = Signal::Unlink {
                    from: from.clone(),
                    id,
                };
                // Already stripped at collect time; unwrap wrapper only.
                let key = to.clone().into_inner();
                if let Some(proc) = table.get_mut(&key) {
                    proc.push_signal(signal);
                    table.pending_wakeups.push(key.clone());
                    outcome.delivered += 1;
                    if id != 0 {
                        // UNLINK_ID_ACK: from = our local pid (to), to = remote (from).
                        // `DistMessage.from` and `.to` are `erly_symbols::Pid`.
                        outcome.replies.push(DistMessage::UnlinkIdAck {
                            id,
                            from: to.into_inner(),
                            to: from.into_inner(),
                        });
                    }
                }
                // Dead pid: silent drop, no ack.
            }

            DistEvent::UnlinkAck { to, from, id } => {
                // Initiator-side: the peer acked our outbound DOP_UNLINK_ID.
                // `Signal::UnlinkAck` drain removes `from` from `to`'s links
                // iff `links_unlinking[from] == id` (replay-safe). `from` is
                // `dreamvm_term::Pid`; `Signal::UnlinkAck.from` is the same.
                let signal = Signal::UnlinkAck { from, id };
                let key = to.into_inner();
                if let Some(proc) = table.get_mut(&key) {
                    proc.push_signal(signal);
                    table.pending_wakeups.push(key);
                    outcome.delivered += 1;
                }
                // Initiator gone: nothing to clear.
            }

            // SetGroupLeader -- DOP_GROUP_LEADER: update the member's GL.
            DistEvent::SetGroupLeader { to, leader } => {
                let key = to.into_inner();
                if let Some(proc) = table.get_mut(&key) {
                    // Signal::SetGroupLeader is queued; drain_signals applies it.
                    proc.push_signal(dreamvm_process::signal_queue::Signal::SetGroupLeader {
                        new_leader: DreamPid::new(leader.into_inner()),
                    });
                    table.pending_wakeups.push(key);
                    outcome.delivered += 1;
                }
                // Dead pid: silent drop per OTP `erts_proc_sig_send_group_leader`.
            }

            // MonitorPName -- DOP_MONITOR_P with a registered-name target.
            // Resolve the name; deliver Signal::Monitor or a noproc reply.
            // Mirrors OTP dist.c:2375-2412.
            DistEvent::MonitorPName { name, ref_, by } => {
                // The wire reply is `{DOP_MONITOR_P_EXIT, Watched, Watcher, Ref,
                // Reason}` (`dist.c:1494-1516`). For a name-target monitor the
                // `Watched` slot (our `from`) is the *name atom* the remote
                // monitored, so the receiver can deliver the immediate `DOWN`
                // as `{Name, Node}` (OTP `dist.c:2367-2408`). Build the atom
                // once and reuse it across the noproc-reply sites.
                let watched_name = MonitorTarget::Name(
                    erly_symbols::Atom::from_utf8(name.as_bytes())
                        .unwrap_or_else(|_| erly_symbols::Atom::from_utf8(b"undefined").unwrap()),
                );
                let noproc_reply = || DistMessage::MonitorPExit {
                    from: watched_name.clone(),
                    to: by.clone().into_inner(),
                    ref_: ref_.clone().into_inner(),
                    reason: erly_etf::Term::Atom(
                        erly_symbols::Atom::from_utf8(b"noproc").expect("noproc is a valid atom"),
                    ),
                };
                let Some(name_idx) = atom_table.by_name(&name) else {
                    // Name never interned: cannot be registered; noproc.
                    outcome.replies.push(noproc_reply());
                    outcome.delivered += 1;
                    continue;
                };
                match table.whereis_name(&name_idx) {
                    Some(RegName::Pid(target)) => {
                        let signal = Signal::Monitor {
                            ref_id: ref_.clone().into_inner(),
                            by: by.clone(),
                        };
                        if let Some(proc) = table.get_mut(&target) {
                            proc.push_signal(signal);
                            table.pending_wakeups.push(target.clone());
                            table.remember_inbound_dist_name_monitor(
                                ref_.inner().clone(),
                                target.clone(),
                            );
                            outcome.name_monitor_binds.push((
                                by.inner().node().as_str().to_owned(),
                                ref_.inner().clone(),
                                target,
                            ));
                            outcome.delivered += 1;
                        } else {
                            // Name resolved but process already gone: noproc.
                            outcome.replies.push(noproc_reply());
                            outcome.delivered += 1;
                        }
                    }
                    // Name resolves to a port or is unregistered: noproc.
                    _ => {
                        outcome.replies.push(noproc_reply());
                        outcome.delivered += 1;
                    }
                }
            }

            // AliasSend -- deliver a message via a process alias.
            //
            // Resolve `alias` in the ProcessTable's alias_table; deliver to
            // the owning pid if found.  Silent drop if the alias was deregistered,
            // matching OTP `erts_proc_sig_send_alias_msg` (alias absent = no-op).
            //
            // OTP citation: `dist.c:2555-2576`.
            DistEvent::AliasSend {
                alias,
                msg,
                priority,
            } => {
                // The alias ref is `dreamvm_term::Ref`; `alias_table` keys on
                // `erly_symbols::Ref`.  `.into_inner()` unwraps the wrapper.
                let alias_inner = alias.into_inner();
                // EEP-76: honour priority ONLY when the wire flag was set AND the
                // resolved alias is itself an active priority alias -- OTP's
                // receiver-side `prio & ERTS_ML_FLG_PRIO_ALIAS` gate
                // (`erl_proc_sig_queue.c`). A priority send to an ordinary alias
                // is an ordinary message.
                let is_prio = priority && table.is_priority_alias(&alias_inner);
                if let Some(owner) = table.resolve_alias(&alias_inner)
                    && table.deliver_external_prio(&owner, msg.into_term(), is_prio)
                {
                    outcome.delivered += 1;
                }
                // Alias absent or process dead: silent drop (OTP semantics).
            }

            // SpawnRequest -- a remote node requested a local spawn.
            //
            // Spawn the process locally, record the MFA spawn intent, then
            // park a DOP_SPAWN_REPLY in outcome.replies for the dist layer
            // to flush back.
            //
            // OTP citation: `dist.c case DOP_SPAWN_REQUEST` (~line 2791).
            DistEvent::SpawnRequest {
                request_id,
                from,
                group_leader,
                module,
                function,
                arity: _arity,
                args,
                link,
                monitor,
            } => {
                let from_inner = from.inner().clone();
                let request_ref = request_id.inner().clone();

                // Atom-table exhaustion is the one pre-spawn failure: a
                // flooding peer cannot mint unbounded module/function atoms.
                // OTP replies `system_limit` on the post-option failure path
                // (`dist.c:3003`); an interning failure is the same class of
                // resource-cap failure.
                let (Ok(module_idx), Ok(func_idx)) =
                    (atom_table.intern(&module), atom_table.intern(&function))
                else {
                    let system_limit = erly_symbols::Atom::from_utf8(b"system_limit")
                        .expect("system_limit is valid");
                    outcome.replies.push(DistMessage::SpawnReply {
                        request_id: request_id.into_inner(),
                        to: from.into_inner(),
                        flags: SpawnReplyFlags::from_raw(0),
                        result: SpawnResult::Error(system_limit),
                        trace_token: None,
                    });
                    outcome.delivered += 1;
                    continue;
                };

                // Collect the ETF-derived arg list (already a DREAM Term).
                let spawn_args = match args.as_term().view() {
                    ReprView::Cons(_, _) => {
                        let mut cur = args.as_term();
                        let mut v = Vec::new();
                        while let ReprView::Cons(pair_h, pair_t) = cur.view() {
                            v.push(pair_h.clone());
                            cur = pair_t;
                        }
                        v
                    }
                    _ => Vec::new(),
                };

                // Transport-neutral application (shared with the sched
                // inbox-drain path). Spawns the child locally without
                // requiring the remote parent in the local table and records
                // the link in the child's link set when requested.
                let reply = match table.apply_dist_spawn_request(
                    &from_inner,
                    &request_ref,
                    group_leader.into_inner(),
                    module_idx,
                    func_idx,
                    spawn_args,
                    link,
                    monitor,
                ) {
                    DistSpawnOutcome::Spawned {
                        child,
                        link_setup,
                        monitor_setup,
                    } => {
                        // Record the dist-side reverse-link entry so the child's
                        // death fires a DOP_EXIT back to the remote parent. The
                        // legacy single-peer path (`route_events`) owns the
                        // PeerConnection's `dist_links`; it inserts the
                        // (child, remote_parent) pair from `ApplyOutcome` after
                        // this returns (it cannot be reached from here -- the
                        // process table has no handle to the connection table).
                        // Bit 0 (link_setup) per `dist.h:185`
                        // ERTS_DIST_SPAWN_FLAG_LINK.
                        if link_setup {
                            outcome
                                .spawn_links
                                .push((child.clone(), from_inner.clone()));
                        }
                        // Parallel reverse-monitor entry: the child's death
                        // fires a DOP_MONITOR_P_EXIT back to the remote watcher.
                        // The (spawn_ref, child, remote_watcher) triple is
                        // inserted into the connection's `dist_monitors` by the
                        // caller (`route_events`), mirroring the link path; the
                        // ref keys the monitor exactly as OTP keys it on the
                        // spawn ref (`erl_process.c:13073`). Bit 1
                        // (monitor_setup) per `dist.h:186`
                        // ERTS_DIST_SPAWN_FLAG_MONITOR.
                        if monitor_setup {
                            outcome.spawn_monitors.push((
                                request_ref.clone(),
                                child.clone(),
                                from_inner.clone(),
                            ));
                        }
                        let flags_raw = u64::from(link_setup) | (u64::from(monitor_setup) << 1);
                        DistMessage::SpawnReply {
                            request_id: request_id.into_inner(),
                            to: from.into_inner(),
                            flags: SpawnReplyFlags::from_raw(flags_raw),
                            result: SpawnResult::Spawned(child),
                            trace_token: None,
                        }
                    }
                    DistSpawnOutcome::Failed => {
                        let system_limit = erly_symbols::Atom::from_utf8(b"system_limit")
                            .expect("system_limit is valid");
                        DistMessage::SpawnReply {
                            request_id: request_id.into_inner(),
                            to: from.into_inner(),
                            flags: SpawnReplyFlags::from_raw(0),
                            result: SpawnResult::Error(system_limit),
                            trace_token: None,
                        }
                    }
                };
                outcome.replies.push(reply);
                outcome.delivered += 1;
            }

            // SpawnReply -- a remote spawn we requested completed.
            //
            // Deliver {spawn_reply, Ref, ok, Pid} or
            // {spawn_reply, Ref, error, Reason} to the waiting local process.
            //
            // OTP: the waiting process receives this message and the preloaded
            // erlang.erl spawn_opt/5 arm unpacks it.
            DistEvent::SpawnReply {
                to,
                request_id,
                ok,
                pid,
                error_reason,
                link,
                monitor,
            } => {
                let wire_key = to.into_inner();
                let key = table
                    .canonical_local_pid(&wire_key)
                    .map(std::borrow::Cow::into_owned)
                    .unwrap_or(wire_key);
                let request_id = table
                    .localize_ref_for_lookup(request_id.inner())
                    .into_owned();

                let reply_state = table.take_dist_spawn_reply_state(&key, &request_id);
                if reply_state.is_none() {
                    let Some(cleanup) = table.take_dist_spawn_cleanup(&key, &request_id) else {
                        continue;
                    };
                    if ok && monitor && cleanup.monitor {
                        outcome
                            .spawn_reply_actions
                            .push(DistSpawnReplyAction::Demonitor(PendingDistDemonitor {
                                target_node: cleanup.peer_node.clone(),
                                watcher: key.clone(),
                                target: pid.inner().clone(),
                                ref_: request_id.clone(),
                                watched_name: None,
                            }));
                    }
                    if ok && link && cleanup.link {
                        let reason = if cleanup.abandoned {
                            Term::atom(
                                ErlAtom::from_utf8(b"abandoned")
                                    .expect("abandoned is a valid atom"),
                            )
                        } else {
                            cleanup
                                .exit_reason
                                .expect("requester-exit cleanup carries its exit reason")
                                .into_term()
                        };
                        outcome.spawn_reply_actions.push(DistSpawnReplyAction::Link(
                            PendingDistSpawnLink {
                                peer_node: cleanup.peer_node,
                                requester: key,
                                child: pid.into_inner(),
                                outcome: DistSpawnLinkOutcome::Exit(reason),
                            },
                        ));
                    }
                    continue;
                }
                let reply_state = reply_state.expect("checked above");

                // Install the confirmed local link half before the reply
                // message. The daemon consumes the queued outcome to bind the
                // connection-side half.
                if ok
                    && link
                    && reply_state.link
                    && let Some(proc) = table.get_mut(&key)
                {
                    proc.rare_mut().links.insert(pid.inner().clone());
                    outcome.spawn_reply_actions.push(DistSpawnReplyAction::Link(
                        PendingDistSpawnLink {
                            peer_node: reply_state.peer_node.clone(),
                            requester: key.clone(),
                            child: pid.inner().clone(),
                            outcome: DistSpawnLinkOutcome::Bind,
                        },
                    ));
                }

                // Install the initiator's local origin monitor on a successful
                // spawn whose reply confirmed the monitor (mirrors the live
                // `apply_dist_events` path in `dreamvm-sched`): the reverse
                // `DOP_MONITOR_P_EXIT` Down is gated on `monitors_out` holding
                // the spawn ref, but the initiating BIF does not record it.
                // OTP records it optimistically at request time (`dist.c:6107`);
                // DREAM installs it on the confirming reply. See the sched path.
                if ok
                    && monitor
                    && reply_state.monitor
                    && let Some(proc) = table.get_mut(&key)
                {
                    proc.rare_mut()
                        .monitors_out
                        .insert(request_id.clone(), pid.inner().clone());
                }

                // `{monitor, [{tag, T}]}` custom DOWN tag: record it keyed by the
                // spawn ref so the reverse `DOP_MONITOR_P_EXIT` Down renames
                // `'DOWN'` -> `T`. Only on a confirmed monitored success.
                if ok
                    && monitor
                    && reply_state.monitor
                    && let Some(tag) = reply_state.monitor_tag.clone()
                {
                    table.monitor_tags.insert(request_id.clone(), tag);
                }

                // Honour `{reply, Mode}`: suppress the success message under
                // `SPAWN_NO_SMSG` (error_only/no), the error message under
                // `SPAWN_NO_EMSG` (success_only/no).
                let suppressed = if ok {
                    reply_state.no_smsg
                } else {
                    reply_state.no_emsg
                };
                if suppressed {
                    continue;
                }

                // Build {Tag, Ref, ok|error, Pid|Reason} with the tag recorded by
                // the initiating BIF.
                let reply_tag = reply_state.reply_tag.into_term();
                let (Ok(ok_idx), Ok(error_idx)) =
                    (atom_table.intern("ok"), atom_table.intern("error"))
                else {
                    continue; // atom table full -- drop (shouldn't happen)
                };

                let msg = if ok {
                    // {Tag, Ref, ok, Pid}
                    Term::tuple(vec![
                        reply_tag,
                        Term::reference(DreamRef::new(request_id)),
                        Term::atom_indexed(ok_idx),
                        Term::pid(DreamPid::new(pid.into_inner())),
                    ])
                } else {
                    let reason = match atom_table.intern(&error_reason) {
                        Ok(idx) => Term::atom_indexed(idx),
                        Err(_) => Term::atom_indexed(error_idx.clone()),
                    };
                    // {Tag, Ref, error, Reason}
                    Term::tuple(vec![
                        reply_tag,
                        Term::reference(DreamRef::new(request_id)),
                        Term::atom_indexed(error_idx),
                        reason,
                    ])
                };

                if table.deliver_external(&key, msg) {
                    outcome.delivered += 1;
                }
            }

            // NodeUp -- deliver {nodeup, Node} to monitor_nodes subscribers.
            // Mirrors Scheduler::apply_dist_events NodeUp arm (chunk 3b).
            DistEvent::NodeUp {
                node,
                connection_id,
                is_hidden,
            } => {
                deliver_nodeup(node.as_str(), connection_id, is_hidden, table, atom_table);
            }

            // NodeDown -- synthesize EXIT/DOWN signals and {nodedown, Node}.
            // Mirrors Scheduler::apply_dist_events NodeDown arm (chunk 3b).
            DistEvent::NodeDown {
                node,
                cause,
                is_hidden,
                notify_node_observers,
                link_pairs,
                local_monitors,
            } => {
                deliver_nodedown(
                    node.as_str(),
                    cause,
                    is_hidden,
                    notify_node_observers,
                    link_pairs,
                    local_monitors,
                    table,
                    atom_table,
                );
            }

            // RegExit -- ALTACT_SIG_SEND exit (op 37) to a registered name.
            // Resolve the name; push a direct (not link-propagated) exit if it
            // names a live local pid. Unresolved name: drop (no noproc reply --
            // OTP drops the message; `dist.c:2654-2683`).
            DistEvent::RegExit {
                name,
                from,
                reason: reason_term,
            } => {
                let Some(name_idx) = atom_table.by_name(&name) else {
                    continue;
                };
                let Some(RegName::Pid(target)) = table.whereis_name(&name_idx) else {
                    continue;
                };
                let exit_reason = term_to_exit_reason(reason_term.into_term());
                let signal = Signal::Exit {
                    from,
                    reason: exit_reason,
                    link_exit: false,
                    normal_kills: false,
                    trace_token: None,
                    // RegExit (exit to a registered name) is a plain EXIT2; the
                    // prio bit is not read for a name-targeted exit.
                    priority: false,
                };
                if let Some(proc) = table.get_mut(&target) {
                    proc.push_signal(signal);
                    table.pending_wakeups.push(target);
                    outcome.delivered += 1;
                }
            }

            // AliasExit -- ALTACT_SIG_SEND exit (op 37) to a process alias.
            // Resolve the alias owner; push a direct exit. Deregistered alias:
            // no-op (`dist.c:2649-2683`).
            DistEvent::AliasExit {
                alias,
                from,
                reason: reason_term,
                priority,
            } => {
                let alias_inner = alias.into_inner();
                let Some(owner) = table.resolve_alias(&alias_inner) else {
                    continue;
                };
                // EEP-76: honour the wire priority flag ONLY when the resolved
                // alias is itself an active priority alias -- OTP's receiver-side
                // `prio & ERTS_ML_FLG_PRIO_ALIAS` gate (`erl_proc_sig_queue.c:4670`),
                // the exit-signal twin of the `AliasSend` priority gate above. A
                // trapping owner then gets the `{'EXIT', ...}` message in its
                // priority prefix; a non-trapping owner dies/absorbs as usual.
                let is_prio = priority && table.is_priority_alias(&alias_inner);
                let exit_reason = term_to_exit_reason(reason_term.into_term());
                let signal = Signal::Exit {
                    from,
                    reason: exit_reason,
                    link_exit: false,
                    normal_kills: false,
                    trace_token: None,
                    priority: is_prio,
                };
                if let Some(proc) = table.get_mut(&owner) {
                    proc.push_signal(signal);
                    table.pending_wakeups.push(owner);
                    outcome.delivered += 1;
                }
            }

            // OTP keys inbound name monitors by ref. Repeating `whereis` here
            // would demonitor a replacement owner after unregister/re-register.
            DistEvent::DemonitorPName { name: _, ref_ } => {
                let Some(target) = table.cancel_inbound_dist_name_monitor(ref_.inner()) else {
                    continue;
                };
                if let Some(proc) = table.get_mut(&target) {
                    proc.push_signal(Signal::Demonitor {
                        ref_id: ref_.into_inner(),
                    });
                    table.pending_wakeups.push(target);
                    outcome.delivered += 1;
                }
            }

            // BusyDistPort / SuspendDistSender / ResumeDistSenders are all
            // OUTBOUND-origin back-pressure events (a local sender crossed, or a
            // peer's queue drained below, the +zdbbl limit); they are produced by
            // the `PeerConnection::take_busy_dist_*` drains on the send path and
            // applied by the scheduler's `apply_dist_events`, never decoded from
            // an inbound wire frame. None can reach this inbound-apply path.
            DistEvent::BusyDistPort { .. }
            | DistEvent::SuspendDistSender { .. }
            | DistEvent::ResumeDistSenders { .. } => {}
        }
    }
    outcome
}

// ---------------------------------------------------------------------------
// Term -> ExitReason conversion (dist-event path)
// ---------------------------------------------------------------------------

/// Build a `{error, malformed_reason}` DREAM `Term` for use as an exit-reason
/// substitute when a peer ships an undecipherable ETF reason.
///
/// Used by [`collect_dist_events`] for the Exit / PayloadExit / Exit2 /
/// PayloadExit2 arms.  The substitution makes the failure observable (a
/// trapping receiver can match `{error, malformed_reason}`) rather than
/// silently dropping the exit signal or substituting an opaque atom.
fn malformed_exit_reason_dream_term(atom_table: &Arc<AtomTable>) -> Term {
    let error_idx = atom_table
        .intern("error")
        .unwrap_or_else(|_| atom_table.intern("undefined").expect("atom table cap"));
    let reason_idx = atom_table
        .intern("malformed_reason")
        .unwrap_or_else(|_| atom_table.intern("undefined").expect("atom table cap"));
    Term::tuple(vec![
        Term::atom_indexed(error_idx),
        Term::atom_indexed(reason_idx),
    ])
}

/// Convert a DREAM `Term` carrying an exit reason to [`ExitReason`].
///
/// Used by [`apply_events_to_table`] when processing [`DistEvent::Exit`]
/// events, where the reason is stored as a `Term` (the Q5 resolution: raw
/// `Term` in `DistEvent` avoids pulling `dreamvm-process` into layer 5).
fn term_to_exit_reason(reason: Term) -> ExitReason {
    match reason.view() {
        ReprView::Atom(idx) => {
            let name = idx.atom().as_str();
            if name == "kill" {
                return ExitReason::Kill;
            }
            if name == "normal" {
                return ExitReason::Normal;
            }
            ExitReason::Abnormal(reason)
        }
        _ => ExitReason::Abnormal(reason),
    }
}

// ---------------------------------------------------------------------------
// NodeUp / NodeDown delivery helpers (used by apply_events_to_table chunk 3b)
// ---------------------------------------------------------------------------

/// Deliver `{nodeup, Node}` / `{nodeup, Node, Info}` to every `monitor_nodes`
/// subscriber, emitting one message per live subscription (`MonitorNodesOpts`)
/// in subscription order -- bare, legacy LIST-info, or MAP-info per the
/// subscription's options.
///
/// Called from [`apply_events_to_table`] for `DistEvent::NodeUp` events.
/// Mirrors the scheduler's `apply_nodeup_to_subscribers` (kept in sync so the
/// single-peer `DistClient` path delivers the same shapes as the sched-drain
/// path). The Info term carries ONLY the keys the subscriber requested, so the
/// `global_name_server` shape `monitor_nodes(true, #{connection_id => true})`
/// receives `{nodeup, Node, #{connection_id => CId}}` (no `node_type`), the
/// clause `global.erl:1433` matches.
///
/// OTP citation: `lib/kernel/src/net_kernel.erl::monitor_nodes/2`;
/// `erts/emulator/beam/dist.c::send_nodes_mon_msgs`.
fn deliver_nodeup(
    node: &str,
    connection_id: Option<u64>,
    is_hidden: bool,
    table: &mut ProcessTable,
    atom_table: &Arc<AtomTable>,
) {
    let (
        Ok(nodeup_idx),
        Ok(node_type_idx),
        Ok(node_type_value_idx),
        Ok(connection_id_idx),
        Ok(undefined_idx),
        Ok(node_atom_idx),
    ) = (
        atom_table.intern("nodeup"),
        atom_table.intern("node_type"),
        atom_table.intern(if is_hidden { "hidden" } else { "visible" }),
        atom_table.intern("connection_id"),
        atom_table.intern("undefined"),
        atom_table.intern(node),
    )
    else {
        return;
    };

    let conn_id_term = match connection_id {
        Some(id) => Term::from(id as i64),
        None => Term::atom_indexed(undefined_idx.clone()),
    };

    // One message per live subscription (`MonitorNodesOpts`), in subscription
    // order, mirroring OTP's per-monitor `send_nodes_mon_msgs` loop. A process
    // holding multiple distinct subscriptions receives one distinct Info shape
    // per subscription. OTP source: `dist.c::send_nodes_mon_msgs`.
    let subscribers: Vec<(ErlPid, Vec<MonitorNodesOpts>)> = table
        .iter_pids()
        .filter_map(|pid| {
            table.get(&pid).and_then(|p| {
                if p.flags.monitor_nodes.is_empty() {
                    None
                } else {
                    Some((pid, p.flags.monitor_nodes.clone()))
                }
            })
        })
        .collect();

    for (pid, subs) in subscribers {
        for opts in subs {
            // OTP per-subscription `node_type` filter (see `helpers.rs`
            // `apply_nodeup_to_subscribers`): a `visible`-only/default
            // subscriber does not see a hidden node's nodeup, and vice versa.
            if !opts.node_type.admits(is_hidden) {
                continue;
            }
            let msg = if opts.is_bare() {
                Term::tuple(vec![
                    Term::atom_indexed(nodeup_idx.clone()),
                    Term::atom_indexed(node_atom_idx.clone()),
                ])
            } else if opts.info_map {
                // Flat-map Info. Key order matches OTP: connection_id, node_type.
                let mut pairs: Vec<(Term, Term)> = Vec::with_capacity(2);
                if opts.conn_id {
                    pairs.push((
                        Term::atom_indexed(connection_id_idx.clone()),
                        conn_id_term.clone(),
                    ));
                }
                if opts.node_type.include_key() {
                    pairs.push((
                        Term::atom_indexed(node_type_idx.clone()),
                        Term::atom_indexed(node_type_value_idx.clone()),
                    ));
                }
                Term::tuple(vec![
                    Term::atom_indexed(nodeup_idx.clone()),
                    Term::atom_indexed(node_atom_idx.clone()),
                    Term::map_from_pairs(pairs),
                ])
            } else {
                // Legacy proplist Info. OTP conses node_type innermost then
                // connection_id outermost, so the list reads
                // `[{connection_id, CId}, {node_type, visible|hidden}]`.
                let mut info_list = Term::nil();
                if opts.node_type.include_key() {
                    info_list = Term::cons(
                        Term::tuple(vec![
                            Term::atom_indexed(node_type_idx.clone()),
                            Term::atom_indexed(node_type_value_idx.clone()),
                        ]),
                        info_list,
                    );
                }
                if opts.conn_id {
                    info_list = Term::cons(
                        Term::tuple(vec![
                            Term::atom_indexed(connection_id_idx.clone()),
                            conn_id_term.clone(),
                        ]),
                        info_list,
                    );
                }
                Term::tuple(vec![
                    Term::atom_indexed(nodeup_idx.clone()),
                    Term::atom_indexed(node_atom_idx.clone()),
                    info_list,
                ])
            };
            table.deliver_external(&pid, msg);
        }
    }
}

/// Deliver EXIT signals (links), DOWN signals (local-origin monitors), and
/// `{nodedown, Node}` messages (monitor_nodes subscribers) to `table`.
///
/// Called from [`apply_events_to_table`] for `DistEvent::NodeDown` events.
/// Mirrors the scheduler's `apply_nodedown_to_table`.
///
/// OTP citation: `erts/emulator/beam/dist.c::erts_do_net_exits`;
/// `lib/kernel/src/net_kernel.erl` nodedown subscriber fan-out.
// Mirrors every NodeDown event field at the direct ProcessTable compatibility
// seam; grouping unrelated booleans only to shorten the signature obscures the
// event contract.
#[allow(clippy::too_many_arguments)]
fn deliver_nodedown(
    node: &str,
    cause: DistInboxNodeDownCause,
    is_hidden: bool,
    notify_node_observers: bool,
    link_pairs: Vec<(DreamPid, DreamPid)>,
    local_monitors: Vec<(DistMonitorRecipient, DreamRef, DistMonitorObject)>,
    table: &mut ProcessTable,
    atom_table: &Arc<AtomTable>,
) {
    table.drop_dist_spawn_cleanup_for_node(node);
    table.resolve_dist_spawn_nodedown(node);
    let reason_atom_name = cause.exit_reason_atom();
    let Ok(reason_idx) = atom_table.intern(reason_atom_name) else {
        return;
    };
    let reason_atom = Term::atom_indexed(reason_idx);

    // 1. Links -> Signal::Exit { reason: noconnection, link_exit: true }.
    // The process-owned scan covers a spawn-reply link confirmed in the same
    // event batch before daemon-side connection bookkeeping could observe it.
    let mut links: std::collections::HashSet<_> = link_pairs
        .into_iter()
        .map(|(local, remote)| (local.into_inner(), remote.into_inner()))
        .collect();
    links.extend(table.remote_link_pairs(node));
    for (key, remote_pid) in links {
        let signal = Signal::Exit {
            from: DreamPid::new(remote_pid),
            reason: ExitReason::Abnormal(reason_atom.clone()),
            link_exit: true,
            normal_kills: false,
            trace_token: None,
            // Link-exit priority is re-derived at the receiver from its own
            // priority_links, not carried on a nodedown/link-teardown signal.
            priority: false,
        };
        if let Some(proc) = table.get_mut(&key) {
            proc.push_signal(signal);
            table.pending_wakeups.push(key);
        }
    }

    // 2. Local-origin monitors -> Signal::Down { reason: noconnection }
    for (recipient, ref_, remote_target) in local_monitors {
        let DistMonitorRecipient::Process(watcher) = recipient else {
            // The direct ProcessTable helper has no off-VM channel registry.
            // The scheduler-facing inbox path handles these completions.
            continue;
        };
        let key = watcher.into_inner();
        let object = match remote_target {
            DistMonitorObject::Pid(pid) => MonitorObject::Pid(pid),
            DistMonitorObject::Name(name) => {
                let (Ok(name), Ok(node)) = (atom_table.intern(&name), atom_table.intern(node))
                else {
                    continue;
                };
                MonitorObject::Name { name, node }
            }
        };
        let signal = Signal::Down {
            ref_id: ref_.into_inner(),
            object,
            reason: reason_atom.clone(),
        };
        if let Some(proc) = table.get_mut(&key) {
            proc.push_signal(signal);
            table.pending_wakeups.push(key);
        }
    }

    // 2.5. Stale PendingDistMonitor entries for the dead node (Option B).
    //
    // Mirrors the same step in `Scheduler::apply_nodedown_to_table`.  See
    // that function's comment for the full explanation; the short version:
    // a queued `PendingDistMonitor` that has not yet been drained by
    // `flush_pending_dist_monitors` must not be forwarded to a reconnected
    // peer connection, or a phantom `local_monitors` entry is created on
    // the new connection.  Drain and synthesise an immediate noconnection
    // DOWN instead.
    let (stale_pending, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut table.pending_dist_monitors)
        .into_iter()
        .partition(|e| e.target_node == node);
    table.pending_dist_monitors = keep;
    for entry in stale_pending {
        let key = entry.watcher.clone();
        let object = match entry.watched_name {
            Some(name) => {
                let (Ok(name), Ok(node)) = (
                    atom_table.intern(name.as_str()),
                    atom_table.intern(&entry.target_node),
                ) else {
                    continue;
                };
                MonitorObject::Name { name, node }
            }
            None => MonitorObject::Pid(DreamPid::new(entry.target)),
        };
        let signal = Signal::Down {
            ref_id: entry.ref_,
            object,
            reason: reason_atom.clone(),
        };
        if let Some(proc) = table.get_mut(&key) {
            proc.push_signal(signal);
            table.pending_wakeups.push(key);
        }
    }

    // 3. monitor_nodes subscribers -> {nodedown, Node[, Info]}
    if notify_node_observers {
        deliver_nodedown_subscribers(node, cause, is_hidden, table, atom_table);
    }
}

/// Deliver `{nodedown, Node}` / `{nodedown, Node, Info}` to every
/// `monitor_nodes` subscriber.
///
/// OTP citation: `lib/kernel/src/net_kernel.erl::send_list/2`.
fn deliver_nodedown_subscribers(
    node: &str,
    cause: DistInboxNodeDownCause,
    is_hidden: bool,
    table: &mut ProcessTable,
    atom_table: &Arc<AtomTable>,
) {
    let (
        Ok(nodedown_idx),
        Ok(node_atom_idx),
        Ok(nodedown_reason_idx),
        Ok(node_type_idx),
        Ok(node_type_value_idx),
        Ok(connection_id_idx),
        Ok(undefined_idx),
    ) = (
        atom_table.intern("nodedown"),
        atom_table.intern(node),
        atom_table.intern("nodedown_reason"),
        atom_table.intern("node_type"),
        atom_table.intern(if is_hidden { "hidden" } else { "visible" }),
        atom_table.intern("connection_id"),
        atom_table.intern("undefined"),
    )
    else {
        return;
    };
    // Subscriber-facing `nodedown_reason`: `disconnect` for a forced
    // `erlang:disconnect_node/1`, `connection_closed` for a passive drop.
    // Centralized on the cause so this router path and the scheduler apply
    // path (dreamvm-sched helpers) stay in lockstep.
    let reason_name = cause.nodedown_reason_atom();
    let Ok(reason_atom_idx) = atom_table.intern(reason_name) else {
        return;
    };

    let subscribers: Vec<(ErlPid, Vec<MonitorNodesOpts>)> = table
        .iter_pids()
        .filter_map(|pid| {
            table.get(&pid).and_then(|p| {
                if p.flags.monitor_nodes.is_empty() {
                    None
                } else {
                    Some((pid, p.flags.monitor_nodes.clone()))
                }
            })
        })
        .collect();

    // Each key (`connection_id`, `node_type`, `nodedown_reason`) is included
    // only when the subscriber requested it (OTP's per-monitor option bits,
    // `dist.c::send_nodes_mon_msgs`). `connection_id` for nodedown is
    // `undefined` (the peer connection is gone).
    let build_list_info = |conn_id: bool, node_type: bool, reason: bool| -> Term {
        let mut info = Term::nil();
        if node_type {
            info = Term::cons(
                Term::tuple(vec![
                    Term::atom_indexed(node_type_idx.clone()),
                    Term::atom_indexed(node_type_value_idx.clone()),
                ]),
                info,
            );
        }
        if reason {
            info = Term::cons(
                Term::tuple(vec![
                    Term::atom_indexed(nodedown_reason_idx.clone()),
                    Term::atom_indexed(reason_atom_idx.clone()),
                ]),
                info,
            );
        }
        if conn_id {
            info = Term::cons(
                Term::tuple(vec![
                    Term::atom_indexed(connection_id_idx.clone()),
                    Term::atom_indexed(undefined_idx.clone()),
                ]),
                info,
            );
        }
        info
    };
    let build_map_info = |conn_id: bool, node_type: bool, reason: bool| -> Term {
        let mut pairs: Vec<(Term, Term)> = Vec::with_capacity(3);
        if conn_id {
            pairs.push((
                Term::atom_indexed(connection_id_idx.clone()),
                Term::atom_indexed(undefined_idx.clone()),
            ));
        }
        if node_type {
            pairs.push((
                Term::atom_indexed(node_type_idx.clone()),
                Term::atom_indexed(node_type_value_idx.clone()),
            ));
        }
        if reason {
            pairs.push((
                Term::atom_indexed(nodedown_reason_idx.clone()),
                Term::atom_indexed(reason_atom_idx.clone()),
            ));
        }
        Term::map_from_pairs(pairs)
    };

    // One message per live subscription, in subscription order. OTP source:
    // `dist.c::send_nodes_mon_msgs`.
    for (pid, subs) in subscribers {
        for opts in subs {
            // OTP per-subscription `node_type` filter (see `helpers.rs`).
            if !opts.node_type.admits(is_hidden) {
                continue;
            }
            let msg = if opts.is_bare() {
                Term::tuple(vec![
                    Term::atom_indexed(nodedown_idx.clone()),
                    Term::atom_indexed(node_atom_idx.clone()),
                ])
            } else {
                let include_node_type = opts.node_type.include_key();
                let info = if opts.info_map {
                    build_map_info(opts.conn_id, include_node_type, opts.reason)
                } else {
                    build_list_info(opts.conn_id, include_node_type, opts.reason)
                };
                Term::tuple(vec![
                    Term::atom_indexed(nodedown_idx.clone()),
                    Term::atom_indexed(node_atom_idx.clone()),
                    info,
                ])
            };
            table.deliver_external(&pid, msg);
        }
    }
}

/// The outcome of routing a single incoming distribution message.
///
/// Callers inspect this to decide whether a signal wakeup is needed (a process
/// received a message or signal and may now be runnable).
#[derive(Debug)]
pub enum RouteOutcome {
    /// The message was delivered to a local pid's mailbox.
    Delivered {
        /// The pid that received the message.
        to: ErlPid,
    },
    /// A signal was pushed onto a local pid's signal queue.
    SignalPushed {
        /// The pid that received the signal.
        to: ErlPid,
    },
    /// A signal was pushed onto a local pid's signal queue AND a control
    /// message must be sent back to the peer on the same connection.
    ///
    /// Used by the OTP-23 unlink protocol: receiving `UNLINK_ID` removes the
    /// link on the local side (via `Signal::Unlink`) and replies with
    /// `UNLINK_ID_ACK` so the originator can finalise its own unlink.  The
    /// pure router cannot perform I/O, so it returns the reply for the async
    /// caller (`DistClient::poll_all`) to flush over the connection.
    ///
    /// OTP: `erl_proc_sig_queue.c:2753` (`reply_dist_unlink_ack`) -- the ack
    /// carries the same `id`, swapped pids, on the same connection.
    SignalPushedWithReply {
        /// The pid that received the signal.
        to: ErlPid,
        /// The control message to send back to the peer.
        reply: Box<DistMessage>,
    },
    /// No local signal was pushed, but a control message must be sent back to
    /// the peer on the same connection.
    ///
    /// Used by `MONITOR_P` against a dead/missing local pid: OTP does not
    /// silently drop -- it immediately replies `DOP_MONITOR_P_EXIT` with reason
    /// `noproc` so the remote `monitor/2` resolves to a `{'DOWN', Ref, process,
    /// Pid, noproc}` instead of hanging.  The pure router cannot perform I/O,
    /// so it returns the reply for the async caller to flush.
    ///
    /// OTP: `dist.c:2379-2412` (case DOP_MONITOR_P, target internal-but-not-
    /// alive -> `erts_dsig_send_m_exit(..., am_noproc)`).
    ReplyOnly {
        /// The control message to send back to the peer.
        reply: Box<DistMessage>,
    },
    /// A monitor recorded on a local process was removed (inbound DEMONITOR_P).
    ///
    /// No signal is enqueued and no wakeup is recorded -- removing a monitor
    /// does not make the target runnable.  The caller counts it as routed.
    ///
    /// OTP: `dist.c:2432-2438` (case DOP_DEMONITOR_P, `is_internal_pid(watched)`
    /// -> `erts_proc_sig_send_dist_demonitor`).
    MonitorRemoved {
        /// The local process whose `monitors_in` entry was removed.
        to: ErlPid,
    },
    /// The target pid was not in the local process table (process already
    /// exited). The message is silently dropped per BEAM semantics.
    ///
    /// OTP: `erts_proc_lookup` can return NULL in `dist.c case DOP_SEND` (line 2519);
    /// the send is silently discarded.
    Dropped,
    /// The message was an unsupported opcode or a shape DREAM does not
    /// handle at v0.3; logged and skipped.
    Skipped {
        /// Human-readable reason.
        reason: &'static str,
    },
}

/// Route a single decoded distribution message to the appropriate local process.
///
/// # Arguments
///
/// - `msg`: the decoded distribution control message from `erly-erldist`.
/// - `table`: mutable reference to the local process table.
/// - `atom_table`: the shared atom intern table; used for ETF->DREAM term conversion.
///
/// # BEAM compatibility
///
/// All routing rules follow OTP's `dist.c` dispatch table (`erts_do_net_exits`
/// and the per-opcode handlers).  Deviations are documented inline.
pub fn route_message(
    msg: Box<DistMessage>,
    table: &mut ProcessTable,
    atom_table: &Arc<AtomTable>,
) -> RouteOutcome {
    match *msg {
        // -----------------------------------------------------------------------
        // SEND (op 2 / 12) -- deliver a message to a local pid by pid.
        //
        // OTP: `dist.c case DOP_SEND` (line 2519) -- `erts_proc_lookup` + `erts_queue_message`.
        // -----------------------------------------------------------------------
        DistMessage::Send { to, message, .. } => {
            trace_pg_payload(&message, "SEND", to.node().as_str(), to.id());
            match etf_to_dream(&message, atom_table) {
                Ok(dream_msg) => {
                    // Strip the EPMD-assigned creation from `to` before the
                    // table lookup: DREAM mints local pids with creation=0,
                    // but a peer stamps the EPMD creation on any local pid
                    // before sending it back. The process table key uses
                    // creation=0, so the lookup would miss without the strip.
                    // See `strip_creation` for the OTP analogue.
                    let target = strip_creation(to);
                    // `deliver_external_user` enqueues, flips Waiting -> Runnable,
                    // and queues the wakeup -- the shape every outside-the-slot
                    // delivery path uses. Without the status flip, the receiver's
                    // `receive` would never re-schedule (the signal-wakeup drain
                    // only wakes Runnable processes). OTP analogue:
                    // `erts_queue_message` raises `ERTS_PROC_LOCKS_NEED_WRITE` so the
                    // scheduler sees the wakeup atomically. Plain `DOP_SEND` (op 2)
                    // is a tokenless USER message: it carries `NIL` and RESETS the
                    // receiver's active seq_trace token (`None` -> RESET), never
                    // PRESERVES (#96a).
                    if table.deliver_external_user(&target, dream_msg, None) {
                        RouteOutcome::Delivered { to: target }
                    } else {
                        // Dead pid: silently drop per BEAM semantics.
                        RouteOutcome::Dropped
                    }
                }
                Err(_) => RouteOutcome::Skipped {
                    reason: "SEND payload contains unsupported ETF shape at v0.3",
                },
            }
        }

        // -----------------------------------------------------------------------
        // SEND_SENDER (op 22 / 23) -- same delivery, sender pid included.
        //
        // OTP: `dist.c case DOP_SEND_SENDER` (line 2518) -- same queue path as SEND; sender pid is
        // used for tracing only and is not surfaced to the receiver.
        // -----------------------------------------------------------------------
        DistMessage::SendSender { to, message, .. } => {
            trace_pg_payload(&message, "SEND_SENDER", to.node().as_str(), to.id());
            match etf_to_dream(&message, atom_table) {
                Ok(dream_msg) => {
                    // Strip EPMD creation before table lookup (same as SEND above).
                    let target = strip_creation(to);
                    // `DOP_SEND_SENDER` (op 22) is a tokenless USER message (the
                    // sender pid is trace-only): RESET the receiver (`None`), never
                    // PRESERVE (#96a; same queue path as `DOP_SEND`).
                    if table.deliver_external_user(&target, dream_msg, None) {
                        RouteOutcome::Delivered { to: target }
                    } else {
                        RouteOutcome::Dropped
                    }
                }
                Err(_) => RouteOutcome::Skipped {
                    reason: "SEND_SENDER payload contains unsupported ETF shape at v0.3",
                },
            }
        }

        // -----------------------------------------------------------------------
        // REG_SEND (op 6 / 16) -- deliver a message to a process registered
        // under a name.
        //
        // OTP: `dist.c case DOP_REG_SEND` -- looks up the registered name via
        // `erts_whereis_name`; delivers to the found pid via `erts_queue_message`.
        //
        // The registered-name table lives on `ProcessTable`
        // (`whereis_name`).  We resolve `to_name` to a local pid and deliver
        // the message exactly like a pid-targeted SEND.  A name that is not
        // interned cannot name a live local process, so we look it up with
        // `by_name` (no interning of peer-supplied bytes) and drop on miss,
        // mirroring OTP's silent drop for an unresolved name
        // (`dist.c:2462-2506`: `erts_whereis_process` returns NULL, the heap
        // fragment is freed, no error to the sender).
        // -----------------------------------------------------------------------
        DistMessage::RegSend {
            to_name,
            message,
            trace_token,
            ..
        } => {
            trace_pg_payload(&message, "REG_SEND", to_name.as_str(), 0);
            let Some(name_idx) = atom_table.by_name(to_name.as_str()) else {
                // Name never interned locally -> no such registered process.
                return RouteOutcome::Dropped;
            };
            // `whereis_name` resolves to a pid OR a port. REG_SEND delivers
            // only to processes (OTP `erts_whereis_process`); a name bound to
            // a port has no mailbox here, so drop it like an unresolved name.
            let Some(RegName::Pid(target)) = table.whereis_name(&name_idx) else {
                // Name not registered (or bound to a port) -> silent drop per OTP.
                return RouteOutcome::Dropped;
            };
            // Decode the trace token from ETF when `DOP_REG_SEND_TT` (op 16).
            // `route_message` is the legacy direct-apply path (still used as a
            // fallback for some message types); it shares the same token install
            // contract as `apply_events_to_table` above.
            let token_term = trace_token
                .as_ref()
                .and_then(|t| etf_to_dream(t, atom_table).ok());
            match etf_to_dream(&message, atom_table) {
                Ok(dream_msg) => {
                    // `DOP_REG_SEND` (op 6) / `DOP_REG_SEND_TT` (op 16) is a USER
                    // message: INSTALL the `_TT` token, RESET on the tokenless plain
                    // send (`None`), never PRESERVE (#96a).
                    if table.deliver_external_user(&target, dream_msg, token_term) {
                        RouteOutcome::Delivered { to: target }
                    } else {
                        RouteOutcome::Dropped
                    }
                }
                Err(_) => RouteOutcome::Skipped {
                    reason: "REG_SEND payload contains unsupported ETF shape at v0.3",
                },
            }
        }

        // -----------------------------------------------------------------------
        // EXIT (op 3 / 13) -- deliver an exit signal to a local process.
        //
        // OTP: `dist.c case DOP_EXIT` (line 2747) -- `erts_proc_sig_send_exit`.
        // Signal model: `erl_proc_sig_queue.c` `ERTS_SIG_Q_OP_EXIT`.
        // -----------------------------------------------------------------------
        DistMessage::Exit {
            from, to, reason, ..
        } => {
            let exit_reason = etf_term_to_exit_reason(&reason, atom_table, &from);
            // DOP_EXIT is link-propagated: OTP routes it through
            // `erts_proc_sig_send_dist_link_exit` (`dist.c:2800`), which uses
            // `ERTS_SIG_Q_OP_EXIT_LINKED`.  The drain removes the link.
            push_exit_signal(table, &to, from, exit_reason, true)
        }

        // -----------------------------------------------------------------------
        // EXIT2 (op 8 / 18) -- a direct `erlang:exit/2` exit signal.
        //
        // OTP: `dist.c case DOP_EXIT2` (line 2808) -- routed through
        // `erts_proc_sig_send_dist_exit` (`dist.c:2868`), using
        // `ERTS_SIG_Q_OP_EXIT` (not link-propagated): no link is removed.
        // -----------------------------------------------------------------------
        DistMessage::Exit2 {
            from, to, reason, ..
        } => {
            let exit_reason = etf_term_to_exit_reason(&reason, atom_table, &from);
            push_exit_signal(table, &to, from, exit_reason, false)
        }

        // -----------------------------------------------------------------------
        // PAYLOAD_EXIT (op 24 / 25) -- exit with payload (DFLAG_EXIT_PAYLOAD).
        //
        // OTP: `dist.c:2621-2640` -- identical semantic to DOP_EXIT (link-
        // propagated), payload variant is a wire-format optimisation.
        // -----------------------------------------------------------------------
        DistMessage::PayloadExit {
            from, to, reason, ..
        } => {
            let exit_reason = etf_term_to_exit_reason(&reason, atom_table, &from);
            push_exit_signal(table, &to, from, exit_reason, true)
        }

        // -----------------------------------------------------------------------
        // PAYLOAD_EXIT2 (op 26 / 27) -- payload exit2 variant (direct exit/2).
        // -----------------------------------------------------------------------
        DistMessage::PayloadExit2 {
            from, to, reason, ..
        } => {
            let exit_reason = etf_term_to_exit_reason(&reason, atom_table, &from);
            push_exit_signal(table, &to, from, exit_reason, false)
        }

        // -----------------------------------------------------------------------
        // LINK (op 1) -- establish a link from a remote process to a local one.
        //
        // OTP: `dist.c case DOP_LINK` (line 2223) -- `erts_proc_sig_send_link`.
        // The link is recorded in the local process's signal queue as
        // `Signal::Link`; the signal-drain loop inserts `from` into `links`.
        // -----------------------------------------------------------------------
        DistMessage::Link { from, to } => {
            let from_pid = DreamPid::new(from);
            let signal = Signal::Link { from: from_pid };
            push_signal_to(table, &to, signal)
        }

        // -----------------------------------------------------------------------
        // MONITOR_P (op 19) -- a remote process establishes a monitor on a local one.
        //
        // OTP: `dist.c case DOP_MONITOR_P` (line 2340) -- `erts_proc_sig_send_monitor`.
        // -----------------------------------------------------------------------
        DistMessage::MonitorP { from, to, ref_ } => {
            // `from` is the remote watcher; `to` is the monitored target (a pid
            // or a registered name); `ref_` is the monitor reference.
            //
            // OTP `dist.c:2340-2380`: `erts_proc_sig_send_monitor` delivers a
            // monitor signal to the local target, which records the watcher in
            // its `monitors_in` table.  When the target later exits, the
            // dist-monitor entry drives the reverse `DOP_MONITOR_P_EXIT`.
            //
            // We push `Signal::Monitor { ref_id, by }`; the drain records
            // `monitors_in[ref] = watcher`.  The reverse DOP_MONITOR_P_EXIT
            // send is the node-side exit hook (see crate docs / report): the
            // watcher pid is remote, so the local exit-cleanup path cannot
            // deliver a local DOWN -- it must emit DOP_MONITOR_P_EXIT over the
            // peer connection.
            match to {
                MonitorTarget::Pid(target_pid) => {
                    let signal = Signal::Monitor {
                        ref_id: ref_.clone(),
                        by: DreamPid::new(from.clone()),
                    };
                    match push_signal_to(table, &target_pid, signal) {
                        // Target already dead/missing: OTP does not drop -- it
                        // replies DOP_MONITOR_P_EXIT with reason `noproc` so the
                        // remote `monitor/2` resolves instead of hanging.
                        //
                        // OTP `dist.c:2379-2412`: internal-but-not-alive watched
                        // pid -> `erts_dsig_send_m_exit(ctx, watcher, watched,
                        // ref, am_noproc)`.  The reply tuple (`dist.c:1494-1513`)
                        // is `{DOP_MONITOR_P_EXIT, watched, watcher, ref, noproc}`
                        // -> `from = watched`, `to = watcher`.
                        RouteOutcome::Dropped => {
                            let noproc = erly_etf::Term::Atom(
                                erly_symbols::Atom::from_utf8(b"noproc")
                                    .expect("noproc is a valid atom"),
                            );
                            let reply = Box::new(DistMessage::MonitorPExit {
                                from: MonitorTarget::Pid(target_pid),
                                to: from,
                                ref_,
                                reason: noproc,
                            });
                            RouteOutcome::ReplyOnly { reply }
                        }
                        other => other,
                    }
                }
                MonitorTarget::Name(name) => {
                    // OTP `dist.c:2375-2378`: resolve via `erts_whereis_name_to_id`.
                    // If undefined or a port, reply noproc immediately.
                    //
                    // The wire reply is `{DOP_MONITOR_P_EXIT, Watched, Watcher,
                    // Ref, Reason}` (`dist.c:1494-1516`). For a name-target
                    // monitor `Watched` is the *name atom* the remote watched,
                    // not the watcher pid -- the receiver delivers the immediate
                    // `DOWN` as `{Name, Node}`. Carry the name atom in `from`.
                    let noproc_reply = || {
                        let noproc = erly_etf::Term::Atom(
                            erly_symbols::Atom::from_utf8(b"noproc")
                                .expect("noproc is a valid atom"),
                        );
                        Box::new(DistMessage::MonitorPExit {
                            from: MonitorTarget::Name(name.clone()),
                            to: from.clone(),
                            ref_: ref_.clone(),
                            reason: noproc,
                        })
                    };
                    let Some(name_idx) = atom_table.by_name(name.as_str()) else {
                        return RouteOutcome::ReplyOnly {
                            reply: noproc_reply(),
                        };
                    };
                    match table.whereis_name(&name_idx) {
                        Some(RegName::Pid(target)) => {
                            let signal = Signal::Monitor {
                                ref_id: ref_.clone(),
                                by: DreamPid::new(from.clone()),
                            };
                            let routed = push_signal_to(table, &target, signal);
                            match routed {
                                RouteOutcome::Dropped => RouteOutcome::ReplyOnly {
                                    reply: noproc_reply(),
                                },
                                other => {
                                    table.bind_inbound_dist_name_monitor(
                                        from.node().as_str().to_owned(),
                                        ref_.clone(),
                                        target,
                                    );
                                    other
                                }
                            }
                        }
                        // Unregistered name or port: noproc.
                        _ => RouteOutcome::ReplyOnly {
                            reply: noproc_reply(),
                        },
                    }
                }
            }
        }

        // -----------------------------------------------------------------------
        // DEMONITOR_P (op 20) -- remove a monitor.
        //
        // OTP `dist.c:2433-2434`: for a pid target,
        // `erts_proc_sig_send_dist_demonitor(watcher, watched, ref)` removes the
        // monitor entry on the local watched process.  DREAM records inbound
        // monitors in the watched process's `monitors_in` (keyed by ref), so the
        // mirror is to drop that entry.
        //
        // In the single-scheduler v0.4 model `demonitor` is already applied
        // synchronously rather than via a queued signal (see
        // `dreamvm_process::signal_queue` module docs), so the removal runs
        // inline here -- symmetric with the MONITOR_P record above.  Name
        // targets stay deferred until the registered-name path lands.
        // -----------------------------------------------------------------------
        DistMessage::DemonitorP { to, ref_, .. } => match to {
            MonitorTarget::Pid(watched) => {
                // Strip EPMD creation before table lookup (see `strip_creation`).
                let key = strip_creation(watched);
                if let Some(proc) = table.get_mut(&key) {
                    // The wire ref carries the EPMD creation; `monitors_in` keys
                    // on the creation-0 mint shape. Strip before removal.
                    proc.rare_opt_mut()
                        .map(|r| r.monitors_in.remove(&strip_ref_creation(&ref_)));
                    RouteOutcome::MonitorRemoved { to: key }
                } else {
                    // Target already gone: nothing to remove, nothing to reply
                    // (OTP's demonitor signal to a dead pid is a no-op).
                    RouteOutcome::Dropped
                }
            }
            MonitorTarget::Name(_) => {
                let normalized_ref = strip_ref_creation(&ref_);
                let Some(target) = table.cancel_inbound_dist_name_monitor(&normalized_ref) else {
                    return RouteOutcome::Dropped;
                };
                let signal = Signal::Demonitor {
                    ref_id: normalized_ref,
                };
                push_signal_to(table, &target, signal)
            }
        },

        // -----------------------------------------------------------------------
        // MONITOR_P_EXIT (op 21) -- a monitored remote process exited.
        //
        // OTP: `dist.c case DOP_MONITOR_P_EXIT` (line 2688) -- `erts_proc_sig_send_monitor_down`.
        // Delivers `Signal::Down` to the local monitoring process.
        // -----------------------------------------------------------------------
        DistMessage::MonitorPExit {
            from,
            to,
            ref_,
            reason,
        } => {
            let normalized_ref = strip_ref_creation(&ref_);
            let object = match from {
                MonitorTarget::Pid(pid) => MonitorObject::Pid(DreamPid::new(pid)),
                MonitorTarget::Name(_) => {
                    let key = strip_creation(to.clone());
                    let Some((name, node)) = table
                        .get(&key)
                        .and_then(|proc| proc.rare_opt())
                        .and_then(|rare| rare.name_monitors_out.get(&normalized_ref))
                        .cloned()
                    else {
                        return RouteOutcome::Dropped;
                    };
                    MonitorObject::Name { name, node }
                }
            };
            match etf_to_dream(&reason, atom_table) {
                Ok(reason_term) => {
                    let signal = Signal::Down {
                        ref_id: normalized_ref,
                        object,
                        reason: reason_term,
                    };
                    push_signal_to(table, &to, signal)
                }
                Err(_) => RouteOutcome::Skipped {
                    reason: "MONITOR_P_EXIT reason contains unsupported ETF shape at v0.3",
                },
            }
        }

        // -----------------------------------------------------------------------
        // PAYLOAD_MONITOR_P_EXIT (op 28) -- payload variant of MONITOR_P_EXIT.
        //
        // OTP: `dist.c case DOP_PAYLOAD_MONITOR_P_EXIT` (line 2687) -- same path as MONITOR_P_EXIT.
        // -----------------------------------------------------------------------
        DistMessage::PayloadMonitorPExit {
            from,
            to,
            ref_,
            reason,
        } => {
            let normalized_ref = strip_ref_creation(&ref_);
            let object = match from {
                MonitorTarget::Pid(pid) => MonitorObject::Pid(DreamPid::new(pid)),
                MonitorTarget::Name(_) => {
                    let key = strip_creation(to.clone());
                    let Some((name, node)) = table
                        .get(&key)
                        .and_then(|proc| proc.rare_opt())
                        .and_then(|rare| rare.name_monitors_out.get(&normalized_ref))
                        .cloned()
                    else {
                        return RouteOutcome::Dropped;
                    };
                    MonitorObject::Name { name, node }
                }
            };
            match etf_to_dream(&reason, atom_table) {
                Ok(reason_term) => {
                    let signal = Signal::Down {
                        ref_id: normalized_ref,
                        object,
                        reason: reason_term,
                    };
                    push_signal_to(table, &to, signal)
                }
                Err(_) => RouteOutcome::Skipped {
                    reason: "PAYLOAD_MONITOR_P_EXIT reason contains unsupported ETF shape at v0.3",
                },
            }
        }

        // -----------------------------------------------------------------------
        // UNLINK_ID (op 35) -- OTP-23 unlink protocol, mandatory at OTP 26+.
        //
        // OTP: `dist.c:2283-2311` enqueues an unlink signal to the local target
        // (`erts_proc_sig_send_dist_unlink`); when the target drains it, OTP
        // replies `UNLINK_ID_ACK` (`erl_proc_sig_queue.c:2753`,
        // `reply_dist_unlink_ack`) on the same connection with the same `id`
        // and swapped pids.  The pure router removes the link via
        // `Signal::Unlink` and returns the ack for the async caller to send.
        // A zero `id` means the peer does not expect an ack (OTP skips it).
        // -----------------------------------------------------------------------
        DistMessage::UnlinkId { id, from, to } => {
            let signal = Signal::Unlink {
                from: DreamPid::new(from.clone()),
                id,
            };
            match push_signal_to(table, &to, signal) {
                RouteOutcome::SignalPushed { to: pushed_to } if id != 0 => {
                    // Ack flows local -> remote: from = our local pid (`to`),
                    // to = the remote unlinker (`from`).
                    let reply = Box::new(DistMessage::UnlinkIdAck {
                        id,
                        from: to,
                        to: from,
                    });
                    RouteOutcome::SignalPushedWithReply {
                        to: pushed_to,
                        reply,
                    }
                }
                other => other,
            }
        }

        // -----------------------------------------------------------------------
        // UNLINK_ID_ACK (op 36) -- the originator's confirmation that the peer
        // processed our unlink.  At v0.4 single-link-per-pair the local unlink
        // already completed when `unlink/1` ran; the ack needs no local action.
        //
        // OTP: `dist.c:2314-2337` -> `erts_proc_sig_send_dist_unlink_ack`
        // finalises the pending-unlink state machine; DREAM has no pending
        // state to clear at v0.4, so this is a no-op.
        // -----------------------------------------------------------------------
        DistMessage::UnlinkIdAck { .. } => RouteOutcome::Skipped {
            reason: "UNLINK_ID_ACK: no pending unlink state to clear at v0.4",
        },

        // -----------------------------------------------------------------------
        // GROUP_LEADER (op 7) -- update a process's group leader.
        //
        // Wire shape: {7, LeaderPid, MemberPid}. Push Signal::SetGroupLeader
        // onto the member's signal queue; drain_signals applies it.
        //
        // OTP: `dist.c:2871-2882` -- `erts_proc_sig_send_group_leader(NULL,
        // to, from, NIL)` where `from = leader`, `to = member`.
        // -----------------------------------------------------------------------
        DistMessage::GroupLeader { from, to } => {
            let signal = Signal::SetGroupLeader {
                new_leader: DreamPid::new(from),
            };
            push_signal_to(table, &strip_creation(to), signal)
        }

        // -----------------------------------------------------------------------
        // SPAWN_REQUEST (ops 29/30) / SPAWN_REPLY (ops 31/32).
        //
        // Handled in the collect_dist_events + apply_events_to_table path.
        // The legacy route_message path never sees these -- they are consumed
        // by collect_dist_events before route_message is called.
        // OTP: `dist.c:2791-2900`.
        // -----------------------------------------------------------------------
        DistMessage::SpawnRequest { .. } => RouteOutcome::Skipped {
            reason: "SPAWN_REQUEST: handled by collect_dist_events + apply_events_to_table",
        },

        DistMessage::SpawnReply { .. } => RouteOutcome::Skipped {
            reason: "SPAWN_REPLY: handled by collect_dist_events + apply_events_to_table",
        },

        // -----------------------------------------------------------------------
        // ALIAS_SEND (ops 33/34) -- send to a process alias (OTP-24+).
        //
        // Resolve the alias ref in the local ProcessTable::alias_table; deliver
        // to the owning pid.  Silent drop if alias is absent (deregistered),
        // matching OTP `erts_proc_sig_send_alias_msg`.
        //
        // OTP: `dist.c:2555-2576`.
        // -----------------------------------------------------------------------
        DistMessage::AliasSend { alias, message, .. } => {
            match etf_to_dream(&message, atom_table) {
                Ok(dream_msg) => {
                    // `alias_table` keys on the creation-0 mint shape; the wire
                    // alias ref carries the EPMD creation -- strip before lookup.
                    let alias_key = strip_ref_creation(&alias);
                    // `DOP_ALIAS_SEND` (op 33) is a tokenless USER message
                    // (`erts_proc_sig_send_alias_msg`): RESET the receiver (`None`),
                    // never PRESERVE (#96a).
                    if let Some(owner) = table.resolve_alias(&alias_key)
                        && table.deliver_external_user(&owner, dream_msg, None)
                    {
                        return RouteOutcome::Delivered { to: owner };
                    }
                    // Alias absent or owner process dead: silent drop.
                    RouteOutcome::Dropped
                }
                Err(_) => RouteOutcome::Skipped {
                    reason: "ALIAS_SEND payload contains unsupported ETF shape",
                },
            }
        }

        // -----------------------------------------------------------------------
        // ALTACT_SIG_SEND (op 37, OTP 28+, DFLAG_ALTACT_SIG).
        //
        // Unified signal replacing ALIAS_SEND (op 33), priority sends, and some
        // exits when DFLAG_ALTACT_SIG is negotiated (the OTP 28+ default).
        //
        // Routing matrix (same logic as collect_dist_events):
        //
        //   is_exit=false, Pid    -> Delivered  (DOP_SEND path)
        //   is_exit=false, Name   -> Delivered  (DOP_REG_SEND path)
        //   is_exit=false, Alias  -> alias_table lookup + deliver (DOP_ALIAS_SEND path)
        //   is_exit=true,  Pid    -> SignalPushed (EXIT2 semantics, not link-propagated)
        //   is_exit=true,  Name   -> resolve + SignalPushed (EXIT2 path)
        //   is_exit=true,  Alias  -> Dropped    (no alias-exit in DREAM ProcessTable)
        //
        // OTP reference: dist.c:1646 (encode), dist.c:2579 (decode),
        // dist.h:182 (DOP_ALTACT_SIG_SEND = 37), dist.h:188-192 (flag bits),
        // dist.h:69 (DFLAG_ALTACT_SIG = 0x20 << 32).
        // -----------------------------------------------------------------------
        DistMessage::AltactSigSend {
            from,
            to,
            is_exit,
            prio,
            payload,
            ..
        } => {
            match (is_exit, to) {
                // ---- message signals (is_exit = false) --------------------
                (false, AltactTarget::Pid(pid)) => match etf_to_dream(&payload, atom_table) {
                    Ok(dream_msg) => {
                        let target = strip_creation(pid.clone());
                        // `DOP_ALTACT_SIG_SEND` (op 37) pid-message form is a
                        // tokenless USER message: RESET the receiver (`None`), never
                        // PRESERVE (#96a).
                        if table.deliver_external_user(&target, dream_msg, None) {
                            RouteOutcome::Delivered { to: target }
                        } else {
                            RouteOutcome::Dropped
                        }
                    }
                    Err(_) => RouteOutcome::Skipped {
                        reason: "ALTACT_SIG_SEND pid-message payload contains unsupported ETF shape",
                    },
                },
                (false, AltactTarget::Name(name)) => {
                    let Some(name_idx) = atom_table.by_name(name.as_str()) else {
                        return RouteOutcome::Dropped;
                    };
                    let Some(RegName::Pid(target)) = table.whereis_name(&name_idx) else {
                        return RouteOutcome::Dropped;
                    };
                    match etf_to_dream(&payload, atom_table) {
                        Ok(dream_msg) => {
                            // `DOP_ALTACT_SIG_SEND` (op 37) name-message form is a
                            // tokenless USER message: RESET the receiver (`None`),
                            // never PRESERVE (#96a).
                            if table.deliver_external_user(&target, dream_msg, None) {
                                RouteOutcome::Delivered { to: target }
                            } else {
                                RouteOutcome::Dropped
                            }
                        }
                        Err(_) => RouteOutcome::Skipped {
                            reason: "ALTACT_SIG_SEND name-message payload contains unsupported ETF shape",
                        },
                    }
                }
                (false, AltactTarget::Alias(alias)) => {
                    // Alias-targeted message: same resolution as DOP_ALIAS_SEND,
                    // but op 37 can carry the EEP-76 priority flag. Honour it only
                    // when the resolved alias is an active priority alias (OTP's
                    // `prio & ERTS_ML_FLG_PRIO_ALIAS` receiver-side gate).
                    match etf_to_dream(&payload, atom_table) {
                        Ok(dream_msg) => {
                            let alias_key = strip_ref_creation(&alias);
                            let is_prio = prio && table.is_priority_alias(&alias_key);
                            if let Some(owner) = table.resolve_alias(&alias_key)
                                && table.deliver_external_prio(&owner, dream_msg, is_prio)
                            {
                                return RouteOutcome::Delivered { to: owner };
                            }
                            RouteOutcome::Dropped
                        }
                        Err(_) => RouteOutcome::Skipped {
                            reason: "ALTACT_SIG_SEND alias-message payload contains unsupported ETF shape",
                        },
                    }
                }

                // ---- exit signals (is_exit = true) ------------------------
                // ALTACT_SIG exit is a direct exit/2 (not link-propagated),
                // matching EXIT2 semantics. OTP: dist.c:2628.
                (true, AltactTarget::Pid(pid)) => {
                    let exit_reason = etf_term_to_exit_reason(&payload, atom_table, &from);
                    push_exit_signal(table, &pid, from.clone(), exit_reason, false)
                }
                (true, AltactTarget::Name(name)) => {
                    let Some(name_idx) = atom_table.by_name(name.as_str()) else {
                        return RouteOutcome::Dropped;
                    };
                    let Some(RegName::Pid(target)) = table.whereis_name(&name_idx) else {
                        return RouteOutcome::Dropped;
                    };
                    let exit_reason = etf_term_to_exit_reason(&payload, atom_table, &from);
                    push_exit_signal(table, &target, from.clone(), exit_reason, false)
                }
                (true, AltactTarget::Alias(alias)) => {
                    // Alias-targeted exit: resolve the alias ref to its owning
                    // pid and deliver the exit (EXIT2 semantics, not
                    // link-propagated). OTP passes the alias ref straight to
                    // `erts_proc_sig_send_dist_exit`, which resolves it to the
                    // owner at delivery time (`dist.c:2649-2683`). A
                    // deregistered / unaliased ref is a no-op.
                    let alias_key = strip_ref_creation(&alias);
                    let Some(owner) = table.resolve_alias(&alias_key) else {
                        return RouteOutcome::Dropped;
                    };
                    let exit_reason = etf_term_to_exit_reason(&payload, atom_table, &from);
                    push_exit_signal(table, &owner, from.clone(), exit_reason, false)
                }
                // Future AltactTarget variant (the enum is #[non_exhaustive]):
                // silently drop until DREAM learns to route it.
                _ => RouteOutcome::Dropped,
            }
        }

        // Catch-all for future DistMessage variants added to erly-erldist.
        _ => RouteOutcome::Skipped {
            reason: "unrecognised DistMessage variant; update router.rs when erly-erldist adds new ops",
        },
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Maximum nesting depth allowed for an inbound dist exit-reason term.
///
/// Mirrors the depth cap applied to `binary_to_term/2` with `[safe]` in OTP.
/// A malicious peer could send a deeply-nested tuple/list tree; bounding depth
/// prevents pathological stack use in `etf_to_dream`.
const MAX_EXIT_REASON_DEPTH: usize = 32;

/// Maximum byte footprint allowed for an inbound dist exit-reason term.
///
/// Counts atoms by their name length, integers by their digit bytes, binaries
/// by their content, and recurses into compound terms.  A 4 KiB ceiling is
/// generous for any legitimate exit reason while blocking payloads designed to
/// OOM the receiver.
const MAX_EXIT_REASON_SIZE_BYTES: usize = 4096;

/// Walk an `erly_etf::Term` and return `(depth, byte_size)`.
///
/// `byte_size` counts the logical content size of each node:
/// - Atoms: name length in bytes.
/// - SmallInteger: 1 byte; Integer: 4 bytes; BigInt: digit slice length.
/// - Float: 8 bytes.
/// - Binary / BitBinary: byte buffer length.
/// - Compound (Tuple, List, Map, NewFun free-vars, NativeRecord fields):
///   sum of their children, depth capped by recursion.
/// - Pid / Port / Ref: 8 bytes each (identity reference, not full wire bytes).
/// - Export: 3 atom name bytes (module + function + 1 for arity).
/// - Nil: 1 byte.
///
/// Returns as soon as either limit is exceeded so the walk is O(min(n, cap)).
fn etf_term_depth_and_size(term: &erly_etf::Term) -> (usize, usize) {
    use erly_etf::Term as T;

    fn walk(t: &T, depth: usize) -> (usize, usize) {
        let self_depth = depth + 1;
        match t {
            T::Nil => (self_depth, 1),
            T::SmallInteger(_) => (self_depth, 1),
            T::Integer(_) => (self_depth, 4),
            T::BigInt(b) => (self_depth, b.digits.len().max(1)),
            T::Float(_) => (self_depth, 8),
            T::Atom(a) => (self_depth, a.as_str().len().max(1)),
            T::Binary(b) => (self_depth, b.len().max(1)),
            T::BitBinary(b) => (self_depth, b.bytes().len().max(1)),
            T::Pid(_) | T::Port(_) | T::Reference(_) => (self_depth, 8),
            T::Export(e) => {
                let sz = e.module.as_str().len() + e.function.as_str().len() + 1;
                (self_depth, sz)
            }
            T::Tuple(elems) => {
                let mut max_d = self_depth;
                let mut total_sz = 0usize;
                for elem in elems {
                    let (d, s) = walk(elem, self_depth);
                    max_d = max_d.max(d);
                    total_sz = total_sz.saturating_add(s);
                    if max_d > MAX_EXIT_REASON_DEPTH || total_sz > MAX_EXIT_REASON_SIZE_BYTES {
                        return (max_d, total_sz);
                    }
                }
                (max_d, total_sz)
            }
            T::List { elements, tail } => {
                let mut max_d = self_depth;
                let mut total_sz = 0usize;
                for elem in elements {
                    let (d, s) = walk(elem, self_depth);
                    max_d = max_d.max(d);
                    total_sz = total_sz.saturating_add(s);
                    if max_d > MAX_EXIT_REASON_DEPTH || total_sz > MAX_EXIT_REASON_SIZE_BYTES {
                        return (max_d, total_sz);
                    }
                }
                let (td, ts) = walk(tail, self_depth);
                (max_d.max(td), total_sz.saturating_add(ts))
            }
            T::Map(pairs) => {
                let mut max_d = self_depth;
                let mut total_sz = 0usize;
                for (k, v) in pairs {
                    for t in [k, v] {
                        let (d, s) = walk(t, self_depth);
                        max_d = max_d.max(d);
                        total_sz = total_sz.saturating_add(s);
                        if max_d > MAX_EXIT_REASON_DEPTH || total_sz > MAX_EXIT_REASON_SIZE_BYTES {
                            return (max_d, total_sz);
                        }
                    }
                }
                (max_d, total_sz)
            }
            T::NewFun(f) => {
                let base = f.module.as_str().len() + 16 + 8; // uniq + pid
                let mut max_d = self_depth;
                let mut total_sz = base;
                for fv in &f.free_vars {
                    let (d, s) = walk(fv, self_depth);
                    max_d = max_d.max(d);
                    total_sz = total_sz.saturating_add(s);
                    if max_d > MAX_EXIT_REASON_DEPTH || total_sz > MAX_EXIT_REASON_SIZE_BYTES {
                        return (max_d, total_sz);
                    }
                }
                (max_d, total_sz)
            }
            T::NativeRecord(r) => {
                let base = r.module.as_str().len() + r.name.as_str().len();
                let mut max_d = self_depth;
                let mut total_sz = base;
                for (_field_name, val) in &r.fields {
                    let (d, s) = walk(val, self_depth);
                    max_d = max_d.max(d);
                    total_sz = total_sz.saturating_add(s);
                    if max_d > MAX_EXIT_REASON_DEPTH || total_sz > MAX_EXIT_REASON_SIZE_BYTES {
                        return (max_d, total_sz);
                    }
                }
                (max_d, total_sz)
            }
        }
    }

    walk(term, 0)
}

/// Convert an ETF term carrying an exit reason to `ExitReason`.
///
/// OTP representation: the atom `kill` from `erlang:exit(Pid, kill)` is
/// the designated kill signal; the atom `normal` is the normal-exit sentinel;
/// everything else is an abnormal reason.
///
/// # Exit-reason validation
///
/// A cookie-authenticated peer is partially trusted, but a malformed reason
/// (an ETF shape that `etf_to_dream` cannot decode) must not silently become
/// a raw unintelligible internal state.  When decode fails, the reason is
/// substituted with `{error, malformed_reason}` -- an observable abnormal
/// exit that a trapping receiver can pattern-match on, rather than a
/// silent drop or a meaningless atom.
///
/// # Depth + size cap (resilience)
///
/// An exit-reason term that exceeds `MAX_EXIT_REASON_DEPTH` (32) or
/// `MAX_EXIT_REASON_SIZE_BYTES` (4 096) is replaced by the atom
/// `oversized_exit_reason` and logged at WARN level naming the peer.  The exit
/// signal is still delivered -- the semantics are preserved; only the reason
/// is sanitised.
///
/// OTP wire spec: `dist.c case DOP_EXIT` (line 2747);
/// `erl_proc_sig_queue.c::handle_exit_signal` (line 4633).
///
/// ERTS does not impose an explicit size cap on dist exit reasons (it trusts
/// the authenticated peer); this cap is a DREAM resilience extension for
/// single-tenant deployments that want defense-in-depth against an unexpected
/// misbehaving peer.
fn etf_term_to_exit_reason(
    reason: &erly_etf::Term,
    atom_table: &Arc<AtomTable>,
    peer: &ErlPid,
) -> ExitReason {
    use erly_etf::Term as EtfTerm;
    match reason {
        EtfTerm::Atom(a) if a.as_str() == "kill" => ExitReason::Kill,
        EtfTerm::Atom(a) if a.as_str() == "normal" => ExitReason::Normal,
        other => {
            // Depth + size guard: walk the ETF tree before decoding.
            let (depth, size) = etf_term_depth_and_size(other);
            if depth > MAX_EXIT_REASON_DEPTH || size > MAX_EXIT_REASON_SIZE_BYTES {
                tracing::warn!(
                    target: "dreamvm_distribution::exit_reason",
                    peer = %peer,
                    depth,
                    size,
                    max_depth = MAX_EXIT_REASON_DEPTH,
                    max_size = MAX_EXIT_REASON_SIZE_BYTES,
                    "dist exit reason from peer exceeds size/depth cap; \
                     substituting oversized_exit_reason atom"
                );
                return oversized_exit_reason_term(atom_table);
            }
            match etf_to_dream(other, atom_table) {
                Ok(t) => ExitReason::Abnormal(t),
                Err(_) => {
                    // Malformed peer reason: substitute {error, malformed_reason}.
                    // A trapping receiver observes this rather than an opaque
                    // internal state; the `error` tag signals the substitution.
                    tracing::debug!(
                        target: "dreamvm_distribution::exit_reason",
                        "dist exit reason could not be decoded from ETF; substituting \
                         {{error, malformed_reason}}"
                    );
                    malformed_reason_term(atom_table)
                }
            }
        }
    }
}

/// Build the `oversized_exit_reason` atom substitution for exit-reason terms
/// that exceed the depth or size cap.
///
/// Returns an `ExitReason::Abnormal` carrying a single atom so a trapping
/// receiver can observe the substitution via pattern-match on
/// `oversized_exit_reason`.
fn oversized_exit_reason_term(atom_table: &Arc<AtomTable>) -> ExitReason {
    let idx = atom_table
        .intern("oversized_exit_reason")
        .unwrap_or_else(|_| atom_table.intern("undefined").expect("atom table cap"));
    ExitReason::Abnormal(Term::atom_indexed(idx))
}

/// Build the `{error, malformed_reason}` substitution term for undecipherable
/// peer exit reasons.
///
/// Used by both `etf_term_to_exit_reason` (legacy route_message path) and
/// `term_to_exit_reason` (apply_events_to_table path).
fn malformed_reason_term(atom_table: &Arc<AtomTable>) -> ExitReason {
    let error_idx = atom_table
        .intern("error")
        .unwrap_or_else(|_| atom_table.intern("undefined").expect("atom table cap"));
    let reason_idx = atom_table
        .intern("malformed_reason")
        .unwrap_or_else(|_| atom_table.intern("undefined").expect("atom table cap"));
    ExitReason::Abnormal(Term::tuple(vec![
        Term::atom_indexed(error_idx),
        Term::atom_indexed(reason_idx),
    ]))
}

/// Push an exit signal onto a local process's signal queue.
///
/// `link_exit` distinguishes a link-propagated exit (DOP_EXIT /
/// DOP_PAYLOAD_EXIT, OTP `ERTS_SIG_Q_OP_EXIT_LINKED`) from a direct
/// `erlang:exit/2` (DOP_EXIT2 / DOP_PAYLOAD_EXIT2, `ERTS_SIG_Q_OP_EXIT`).
/// The drain path consults the flag to remove the link from the receiver's
/// link set on a link-propagated exit, mirroring
/// `erl_proc_sig_queue.c:4714` (`erts_link_tree_delete`).
fn push_exit_signal(
    table: &mut ProcessTable,
    to: &ErlPid,
    from: ErlPid,
    reason: ExitReason,
    link_exit: bool,
) -> RouteOutcome {
    // Exit-to trace: matches the registered name of the local target
    // receiving a cross-node exit signal (DOP_EXIT / DOP_EXIT2 / their
    // PAYLOAD variants). Lookup uses the stripped creation key because
    // the table is indexed without creation; the trace fires before
    // push_signal_to performs the same lookup, so a match here proves
    // the inbound signal will reach the table. Enable with:
    //   DREAM_LOG=dreamvm_distribution::exit_to=trace \
    //   DREAMVM_TRACE_EXIT_TO=<registered-name>
    if tracing::enabled!(target: "dreamvm_distribution::exit_to", tracing::Level::TRACE)
        && let Ok(target_name) = std::env::var("DREAMVM_TRACE_EXIT_TO")
    {
        let key = strip_creation(to.clone());
        let to_label = table
            .registered_name(&key)
            .map(|atom| atom.as_str().to_string());
        if to_label.as_deref() == Some(target_name.as_str()) {
            let via = if link_exit {
                "dist-link-prop"
            } else {
                "dist-exit/2"
            };
            tracing::trace!(
                target: "dreamvm_distribution::exit_to",
                from = ?from,
                to = ?key,
                to_name = %target_name,
                reason = ?reason,
                link_exit,
                via,
                "exit_to",
            );
        }
    }
    let from_dream = DreamPid::new(from);
    let signal = Signal::Exit {
        from: from_dream,
        reason,
        link_exit,
        // A cross-node exit signal is never a self-exit (sender and receiver
        // live on different nodes), so the NORMAL_KILLS quirk never applies.
        normal_kills: false,
        trace_token: None,
        // Plain dist EXIT/EXIT2 / link-exit: priority is either not read (plain
        // EXIT) or re-derived at the receiver (link-exit).
        priority: false,
    };
    push_signal_to(table, to, signal)
}

/// Push a typed signal onto the signal queue of the process identified by `to`.
///
/// Returns `SignalPushed` on success, `Dropped` if the pid is not in the table.
///
/// `to` is normalised to `creation = 0` before the table lookup, matching the
/// `strip_creation` rationale on the SEND / SEND_SENDER arms: DREAM's process-
/// table key includes creation, but DREAM mints local pids with creation = 0
/// and the inbound `to` field carries the EPMD-assigned creation. Without
/// stripping, every cross-node Link / Exit / Monitor / Demonitor / Unlink
/// signal silently drops on the receive side. OTP source: `erts_proc_lookup`
/// (dist.c) ignores creation for local pids.
fn push_signal_to(table: &mut ProcessTable, to: &ErlPid, signal: Signal) -> RouteOutcome {
    let key = strip_creation(to.clone());
    if let Some(proc) = table.get_mut(&key) {
        proc.push_signal(signal);
        table.pending_wakeups.push(key.clone());
        RouteOutcome::SignalPushed { to: key }
    } else {
        RouteOutcome::Dropped
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_process::{ProcessTable, signal_queue::Signal};
    use erly_erldist::AltactTarget;
    use erly_erldist_tokio::DistMessage;
    use erly_etf::Term as EtfTerm;
    use erly_symbols::{Atom as ErlAtom, Pid as ErlPid, Ref as ErlRef};

    fn atom_table() -> Arc<AtomTable> {
        Arc::new(AtomTable::default())
    }

    fn process_table(at: &Arc<AtomTable>) -> ProcessTable {
        ProcessTable::new(Arc::clone(at))
    }

    fn make_erl_pid(name: &str) -> ErlPid {
        let node = name.parse::<ErlAtom>().unwrap();
        ErlPid::new(node, 1, 0, 0)
    }

    fn make_erl_ref(n: u32) -> ErlRef {
        let node = "nonode@nohost".parse::<ErlAtom>().unwrap();
        ErlRef::new(node, 0, &[n]).expect("valid ref")
    }

    fn spawn_pid(table: &mut ProcessTable) -> ErlPid {
        use dreamvm_process::SpawnOpts;
        table.spawn(SpawnOpts::default())
    }

    fn off(term: dreamvm_term::Term) -> dreamvm_term::OffHeapTerm {
        dreamvm_term::OffHeapTerm::detach(&term)
    }

    // -----------------------------------------------------------------------
    // SEND routing
    // -----------------------------------------------------------------------

    #[test]
    fn send_to_live_pid_delivers_message() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);

        let msg = Box::new(DistMessage::Send {
            to: pid.clone(),
            message: EtfTerm::Integer(42),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::Delivered { .. }));

        // Confirm message is in the mailbox.
        let proc = table.get(&pid).unwrap();
        assert_eq!(proc.inbox.message_len(), 1);
    }

    #[test]
    fn send_to_dead_pid_is_dropped() {
        let at = atom_table();
        let mut table = process_table(&at);
        let dead_pid = make_erl_pid("nonode@nohost");

        let msg = Box::new(DistMessage::Send {
            to: dead_pid,
            message: EtfTerm::Integer(1),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::Dropped));
    }

    // -----------------------------------------------------------------------
    // EXIT signal routing
    // -----------------------------------------------------------------------

    #[test]
    fn exit_normal_pushes_signal() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let from = make_erl_pid("sender@host");

        let msg = Box::new(DistMessage::Exit {
            from: from.clone(),
            to: pid.clone(),
            reason: EtfTerm::Atom(ErlAtom::from_utf8(b"normal").unwrap()),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::SignalPushed { .. }));

        let proc = table.get(&pid).unwrap();
        assert!(proc.has_pending_signals());
        // Wakeups recorded.
        assert!(!table.pending_wakeups.is_empty());
    }

    #[test]
    fn exit_kill_pushes_kill_signal() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let from = make_erl_pid("sender@host");

        let msg = Box::new(DistMessage::Exit {
            from: from.clone(),
            to: pid.clone(),
            reason: EtfTerm::Atom(ErlAtom::from_utf8(b"kill").unwrap()),
            trace_token: None,
        });

        route_message(msg, &mut table, &at);

        let proc = table.get_mut(&pid).unwrap();
        let sig = proc.next_signal().unwrap();
        assert!(matches!(
            sig,
            Signal::Exit {
                reason: ExitReason::Kill,
                ..
            }
        ));
    }

    /// DOP_EXIT is link-propagated: the pushed signal must carry
    /// `link_exit == true` so the drain removes the link.  DOP_EXIT2 is a
    /// direct `exit/2` and must carry `link_exit == false`.
    #[test]
    fn exit_sets_link_exit_true_exit2_sets_false() {
        let at = atom_table();
        let mut table = process_table(&at);
        let from = make_erl_pid("sender@host");

        // DOP_EXIT -> link_exit == true.
        let pid_link = spawn_pid(&mut table);
        route_message(
            Box::new(DistMessage::Exit {
                from: from.clone(),
                to: pid_link.clone(),
                reason: EtfTerm::Atom(ErlAtom::from_utf8(b"crash").unwrap()),
                trace_token: None,
            }),
            &mut table,
            &at,
        );
        let sig = table.get_mut(&pid_link).unwrap().next_signal().unwrap();
        assert!(
            matches!(
                sig,
                Signal::Exit {
                    link_exit: true,
                    ..
                }
            ),
            "DOP_EXIT must set link_exit=true (ERTS_SIG_Q_OP_EXIT_LINKED)"
        );

        // DOP_EXIT2 -> link_exit == false.
        let pid_exit2 = spawn_pid(&mut table);
        route_message(
            Box::new(DistMessage::Exit2 {
                from: from.clone(),
                to: pid_exit2.clone(),
                reason: EtfTerm::Atom(ErlAtom::from_utf8(b"crash").unwrap()),
                trace_token: None,
            }),
            &mut table,
            &at,
        );
        let sig = table.get_mut(&pid_exit2).unwrap().next_signal().unwrap();
        assert!(
            matches!(
                sig,
                Signal::Exit {
                    link_exit: false,
                    ..
                }
            ),
            "DOP_EXIT2 must set link_exit=false (ERTS_SIG_Q_OP_EXIT)"
        );

        // DOP_PAYLOAD_EXIT follows DOP_EXIT (link-propagated).
        let pid_payload = spawn_pid(&mut table);
        route_message(
            Box::new(DistMessage::PayloadExit {
                from,
                to: pid_payload.clone(),
                reason: EtfTerm::Atom(ErlAtom::from_utf8(b"crash").unwrap()),
                trace_token: None,
            }),
            &mut table,
            &at,
        );
        let sig = table.get_mut(&pid_payload).unwrap().next_signal().unwrap();
        assert!(
            matches!(
                sig,
                Signal::Exit {
                    link_exit: true,
                    ..
                }
            ),
            "DOP_PAYLOAD_EXIT must set link_exit=true"
        );
    }

    #[test]
    fn exit_abnormal_pushes_abnormal_signal() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let from = make_erl_pid("sender@host");

        let msg = Box::new(DistMessage::Exit {
            from,
            to: pid.clone(),
            reason: EtfTerm::Atom(ErlAtom::from_utf8(b"oops").unwrap()),
            trace_token: None,
        });

        route_message(msg, &mut table, &at);

        let proc = table.get_mut(&pid).unwrap();
        let sig = proc.next_signal().unwrap();
        assert!(matches!(
            sig,
            Signal::Exit {
                reason: ExitReason::Abnormal(_),
                ..
            }
        ));
    }

    // -----------------------------------------------------------------------
    // LINK signal routing
    // -----------------------------------------------------------------------

    #[test]
    fn link_pushes_link_signal() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let from = make_erl_pid("remote@host");

        let msg = Box::new(DistMessage::Link {
            from: from.clone(),
            to: pid.clone(),
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::SignalPushed { .. }));

        let proc = table.get_mut(&pid).unwrap();
        let sig = proc.next_signal().unwrap();
        assert!(matches!(sig, Signal::Link { .. }));
    }

    // -----------------------------------------------------------------------
    // MONITOR_P_EXIT signal routing
    // -----------------------------------------------------------------------

    #[test]
    fn monitor_p_exit_pushes_down_signal() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let from_pid = make_erl_pid("monitored@host");
        let ref_ = make_erl_ref(77);

        let msg = Box::new(DistMessage::MonitorPExit {
            from: MonitorTarget::Pid(from_pid.clone()),
            to: pid.clone(),
            ref_: ref_.clone(),
            reason: EtfTerm::Atom(ErlAtom::from_utf8(b"normal").unwrap()),
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::SignalPushed { .. }));

        let proc = table.get_mut(&pid).unwrap();
        let sig = proc.next_signal().unwrap();
        assert!(matches!(sig, Signal::Down { .. }));
    }

    // -----------------------------------------------------------------------
    // SEND wakeup propagation (must-fix 1 regression)
    // -----------------------------------------------------------------------

    /// Inbound SEND to a *Waiting* pid must push the pid into
    /// `pending_wakeups` so the scheduler can wake a parked process.
    ///
    /// Regression test for C2 fix-pass: SEND delivery previously deposited
    /// the message without recording a wakeup, leaving Waiting processes
    /// stranded. Post-#46: `deliver_external` only generates a wakeup
    /// when the receiver is parked (`Waiting`) -- a `Runnable` receiver
    /// is already scheduled and a redundant wake would just feed the
    /// dedup guard. Test parks the receiver first to exercise the live
    /// case.
    #[test]
    fn send_to_waiting_pid_populates_wakeup_vec() {
        use dreamvm_process::ProcessStatus;
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        table.get_mut(&pid).unwrap().status = ProcessStatus::Waiting;

        let msg = Box::new(DistMessage::Send {
            to: pid.clone(),
            message: EtfTerm::Integer(42),
            trace_token: None,
        });

        route_message(msg, &mut table, &at);

        assert!(
            !table.pending_wakeups.is_empty(),
            "wakeup must be recorded after SEND to a Waiting receiver"
        );
        assert_eq!(
            table.pending_wakeups[0], pid,
            "wakeup pid must be the delivery target"
        );
    }

    /// Inbound SEND to a *Runnable* pid must NOT generate a redundant
    /// wakeup: the receiver is already on the run queue. Post-#46 fix
    /// dedup at `deliver_external` saves the scheduler one drain entry
    /// per cross-node message to an already-scheduled process.
    #[test]
    fn send_to_runnable_pid_skips_redundant_wakeup() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        // Default spawn leaves the process Runnable.

        let msg = Box::new(DistMessage::Send {
            to: pid.clone(),
            message: EtfTerm::Integer(42),
            trace_token: None,
        });

        route_message(msg, &mut table, &at);

        assert!(
            table.pending_wakeups.is_empty(),
            "no wakeup obligation for a Runnable receiver (already scheduled)"
        );
    }

    /// Inbound SEND_SENDER to a *Waiting* pid must populate `pending_wakeups`.
    #[test]
    fn send_sender_to_waiting_pid_populates_wakeup_vec() {
        use dreamvm_process::ProcessStatus;
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        table.get_mut(&pid).unwrap().status = ProcessStatus::Waiting;
        let from = make_erl_pid("sender@host");

        let msg = Box::new(DistMessage::SendSender {
            from,
            to: pid.clone(),
            message: EtfTerm::Integer(7),
            trace_token: None,
        });

        route_message(msg, &mut table, &at);

        assert!(
            !table.pending_wakeups.is_empty(),
            "wakeup must be recorded after SEND_SENDER to a Waiting receiver"
        );
        assert_eq!(
            table.pending_wakeups[0], pid,
            "wakeup pid must be the delivery target"
        );
    }

    // -----------------------------------------------------------------------
    // SEND_SENDER routing
    // -----------------------------------------------------------------------

    #[test]
    fn send_sender_delivers_message() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let from = make_erl_pid("sender@host");

        let msg = Box::new(DistMessage::SendSender {
            from: from.clone(),
            to: pid.clone(),
            message: EtfTerm::Integer(99),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::Delivered { .. }));

        let proc = table.get(&pid).unwrap();
        assert_eq!(proc.inbox.message_len(), 1);
    }

    // -----------------------------------------------------------------------
    // Skipped / deferred paths
    // -----------------------------------------------------------------------

    /// REG_SEND to a name that is not registered locally is silently
    /// dropped, matching OTP `dist.c:2462-2506` (unresolved name -> heap
    /// fragment freed, no error to sender).
    #[test]
    fn reg_send_to_unregistered_name_is_dropped() {
        let at = atom_table();
        let mut table = process_table(&at);
        let from = make_erl_pid("sender@host");
        let to_name = ErlAtom::from_utf8(b"no_such_name").unwrap();

        let msg = Box::new(DistMessage::RegSend {
            from,
            to_name,
            message: EtfTerm::Nil,
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::Dropped));
    }

    /// REG_SEND to a registered name resolves via the name table and
    /// delivers to the resolved pid's mailbox, recording a wakeup when
    /// the resolved process is parked (Waiting).
    #[test]
    fn reg_send_to_registered_name_delivers() {
        use dreamvm_process::ProcessStatus;
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let name_idx = at.intern("worker").unwrap();
        table.register_name(name_idx, pid.clone()).unwrap();
        // Park the receiver so the wakeup obligation is exercised; a
        // Runnable receiver would not generate one post-#46.
        table.get_mut(&pid).unwrap().status = ProcessStatus::Waiting;
        let from = make_erl_pid("sender@host");

        let msg = Box::new(DistMessage::RegSend {
            from,
            to_name: ErlAtom::from_utf8(b"worker").unwrap(),
            message: EtfTerm::Integer(123),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::Delivered { .. }));

        let proc = table.get(&pid).unwrap();
        assert_eq!(
            proc.inbox.message_len(),
            1,
            "message must reach the named pid"
        );
        assert!(
            !table.pending_wakeups.is_empty(),
            "REG_SEND delivery must record a wakeup for a Waiting receiver"
        );
    }

    // -----------------------------------------------------------------------
    // MONITOR_P routing
    // -----------------------------------------------------------------------

    /// MONITOR_P with a pid target pushes a `Signal::Monitor` so the local
    /// target records the remote watcher in `monitors_in`.
    #[test]
    fn monitor_p_pid_target_pushes_monitor_signal() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let watcher = make_erl_pid("watcher@host");
        let ref_ = make_erl_ref(55);

        let msg = Box::new(DistMessage::MonitorP {
            from: watcher.clone(),
            to: MonitorTarget::Pid(pid.clone()),
            ref_,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::SignalPushed { .. }));

        let sig = table.get_mut(&pid).unwrap().next_signal().unwrap();
        match sig {
            Signal::Monitor { by, .. } => {
                assert_eq!(by.inner(), &watcher, "watcher must be the remote pid");
            }
            other => panic!("expected Signal::Monitor; got {other:?}"),
        }
    }

    /// MONITOR_P against a local pid that is dead/missing must reply with a
    /// `DOP_MONITOR_P_EXIT` carrying reason `noproc`, not silently drop.
    ///
    /// OTP `dist.c:2379-2412`: when the watched pid is internal but
    /// `erts_proc_sig_send_monitor` fails (target not alive), OTP falls through
    /// to `erts_dsig_send_m_exit(ctx, watcher, watched, ref, am_noproc)`.  The
    /// reply tuple is `{DOP_MONITOR_P_EXIT, watched, watcher, ref, noproc}`
    /// (`dist.c:1494-1513`), i.e. `from = watched`, `to = watcher`.
    #[test]
    fn monitor_p_dead_pid_replies_noproc() {
        let at = atom_table();
        let mut table = process_table(&at);
        // Never spawned -> not in the table (mirrors an already-exited pid).
        let dead = make_erl_pid("nonode@nohost");
        let watcher = make_erl_pid("watcher@host");
        let ref_ = make_erl_ref(91);

        let msg = Box::new(DistMessage::MonitorP {
            from: watcher.clone(),
            to: MonitorTarget::Pid(dead.clone()),
            ref_: ref_.clone(),
        });

        let outcome = route_message(msg, &mut table, &at);
        match outcome {
            RouteOutcome::ReplyOnly { reply } => match *reply {
                DistMessage::MonitorPExit {
                    from,
                    to,
                    ref_: r,
                    reason,
                } => {
                    assert_eq!(
                        from,
                        MonitorTarget::Pid(dead),
                        "noproc reply `from` must be the watched (dead) pid"
                    );
                    assert_eq!(to, watcher, "noproc reply `to` must be the remote watcher");
                    assert_eq!(r, ref_, "noproc reply must echo the monitor ref");
                    assert!(
                        matches!(reason, EtfTerm::Atom(a) if a.as_str() == "noproc"),
                        "reason must be the atom noproc"
                    );
                }
                other => panic!("expected MonitorPExit reply; got {other:?}"),
            },
            other => panic!("expected ReplyOnly with a noproc MONITOR_P_EXIT; got {other:?}"),
        }
    }

    /// MONITOR_P with an unregistered name target replies noproc immediately,
    /// and the reply's `from` (watched) slot must be the *name atom* -- not the
    /// watcher pid. OTP delivers the immediate `DOWN` as `{Name, Node}`, so the
    /// wire `Watched` field must carry the monitored name.
    ///
    /// OTP `dist.c:2375-2408`: `erts_whereis_name_to_id` returns `am_undefined`
    /// when the name is not registered; the handler replies `noproc` via
    /// `erts_dsig_send_m_exit(ctx, watcher, watched, ref, am_noproc)` where
    /// `watched` is the atom name. Wire shape `dist.c:1494-1516`:
    /// `{DOP_MONITOR_P_EXIT, Watched, Watcher, Ref, Reason}`.
    #[test]
    fn monitor_p_unregistered_name_replies_noproc_with_name_as_watched() {
        let at = atom_table();
        let mut table = process_table(&at);
        let watcher = make_erl_pid("watcher@host");
        let ref_ = make_erl_ref(56);
        let name = ErlAtom::from_utf8(b"some_name").unwrap();

        let msg = Box::new(DistMessage::MonitorP {
            from: watcher.clone(),
            to: MonitorTarget::Name(name.clone()),
            ref_: ref_.clone(),
        });

        let outcome = route_message(msg, &mut table, &at);
        match outcome {
            RouteOutcome::ReplyOnly { reply } => match *reply {
                DistMessage::MonitorPExit {
                    from,
                    to,
                    ref_: r,
                    reason,
                } => {
                    assert_eq!(
                        from,
                        MonitorTarget::Name(name),
                        "noproc reply `from` must be the watched name atom, not the watcher pid"
                    );
                    assert_eq!(to, watcher, "noproc reply `to` must be the remote watcher");
                    assert_eq!(r, ref_, "noproc reply must echo the monitor ref");
                    assert!(
                        matches!(reason, EtfTerm::Atom(a) if a.as_str() == "noproc"),
                        "reason must be the atom noproc"
                    );
                }
                other => panic!("expected MonitorPExit reply; got {other:?}"),
            },
            other => panic!("expected ReplyOnly with a noproc MONITOR_P_EXIT; got {other:?}"),
        }
    }

    /// MONITOR_P with a registered name target pushes Signal::Monitor.
    ///
    /// OTP `dist.c:2387-2412`: when the name resolves to a live pid,
    /// `erts_proc_sig_send_monitor` is called on the target.
    #[test]
    fn monitor_p_registered_name_delivers_monitor_signal() {
        let at = atom_table();
        let mut table = process_table(&at);
        let target = spawn_pid(&mut table);
        // Register the target under an atom name.
        let name_idx = at.intern("myserver").unwrap();
        table
            .register_name(name_idx.clone(), target.clone())
            .expect("register should succeed");
        let watcher = make_erl_pid("watcher@host");
        let ref_ = make_erl_ref(88);

        let msg = Box::new(DistMessage::MonitorP {
            from: watcher,
            to: MonitorTarget::Name(ErlAtom::from_utf8(b"myserver").unwrap()),
            ref_: ref_.clone(),
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(
            matches!(outcome, RouteOutcome::SignalPushed { .. }),
            "MONITOR_P to a registered name must push Signal::Monitor; got {outcome:?}"
        );
        // The target should have a Monitor signal in its queue.
        let proc = table.get(&target).unwrap();
        assert_eq!(proc.inbox.signal_len(), 1, "one signal queued");
    }

    /// DEMONITOR_P with a pid target removes the monitor recorded on the local
    /// watched process (`monitors_in`), mirroring the MONITOR_P path.
    ///
    /// OTP `dist.c:2433-2434`: `is_internal_pid(watched)` ->
    /// `erts_proc_sig_send_dist_demonitor(watcher, watched, ref)`, which
    /// removes the monitor entry on the local target.
    #[test]
    fn demonitor_p_pid_target_removes_local_monitor() {
        let at = atom_table();
        let mut table = process_table(&at);
        let watched = spawn_pid(&mut table);
        let watcher = make_erl_pid("watcher@host");
        let ref_ = make_erl_ref(64);

        // Record the inbound monitor on the local target as the MONITOR_P
        // drain would (`monitors_in[ref] = watcher`).
        table
            .get_mut(&watched)
            .unwrap()
            .rare_mut()
            .monitors_in
            .insert(ref_.clone(), watcher.clone());

        let msg = Box::new(DistMessage::DemonitorP {
            from: watcher,
            to: MonitorTarget::Pid(watched.clone()),
            ref_: ref_.clone(),
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(
            matches!(outcome, RouteOutcome::MonitorRemoved { .. }),
            "DEMONITOR_P to a live local pid must act, not Skip; got {outcome:?}"
        );
        assert!(
            !table
                .get(&watched)
                .unwrap()
                .rare_opt()
                .is_some_and(|r| r.monitors_in.contains_key(&ref_)),
            "DEMONITOR_P must remove the local monitors_in entry"
        );
    }

    // -----------------------------------------------------------------------
    // UNLINK_ID / UNLINK_ID_ACK routing
    // -----------------------------------------------------------------------

    /// UNLINK_ID to a live local pid pushes a `Signal::Unlink` and returns an
    /// UNLINK_ID_ACK reply with swapped pids and the same id.
    #[test]
    fn unlink_id_pushes_unlink_and_replies_ack() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let remote = make_erl_pid("remote@host");

        let msg = Box::new(DistMessage::UnlinkId {
            id: 42,
            from: remote.clone(),
            to: pid.clone(),
        });

        let outcome = route_message(msg, &mut table, &at);
        match outcome {
            RouteOutcome::SignalPushedWithReply { to, reply } => {
                assert_eq!(to, pid);
                match *reply {
                    DistMessage::UnlinkIdAck { id, from, to } => {
                        assert_eq!(id, 42, "ack must echo the unlink id");
                        assert_eq!(from, pid, "ack from must be the local pid");
                        assert_eq!(to, remote, "ack to must be the remote unlinker");
                    }
                    other => panic!("expected UnlinkIdAck reply; got {other:?}"),
                }
            }
            other => panic!("expected SignalPushedWithReply; got {other:?}"),
        }

        // The pushed signal is a Signal::Unlink from the remote pid.
        let sig = table.get_mut(&pid).unwrap().next_signal().unwrap();
        assert!(matches!(sig, Signal::Unlink { .. }));
    }

    /// UNLINK_ID with id == 0 means the peer expects no ack (OTP skips it).
    #[test]
    fn unlink_id_zero_id_no_ack() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let remote = make_erl_pid("remote@host");

        let msg = Box::new(DistMessage::UnlinkId {
            id: 0,
            from: remote,
            to: pid.clone(),
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(
            matches!(outcome, RouteOutcome::SignalPushed { .. }),
            "id==0 must push the unlink but produce no ack"
        );
    }

    /// UNLINK_ID to a dead pid is dropped, with no ack.
    #[test]
    fn unlink_id_to_dead_pid_dropped() {
        let at = atom_table();
        let mut table = process_table(&at);
        let dead = make_erl_pid("nonode@nohost");
        let remote = make_erl_pid("remote@host");

        let msg = Box::new(DistMessage::UnlinkId {
            id: 7,
            from: remote,
            to: dead,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::Dropped));
    }

    /// UNLINK_ID_ACK is a no-op at v0.4 (no pending unlink state to clear).
    #[test]
    fn unlink_id_ack_is_noop() {
        let at = atom_table();
        let mut table = process_table(&at);
        let a = make_erl_pid("a@host");
        let b = make_erl_pid("b@host");

        let msg = Box::new(DistMessage::UnlinkIdAck {
            id: 1,
            from: a,
            to: b,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::Skipped { .. }));
    }

    #[test]
    fn payload_exit_pushes_signal() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let from = make_erl_pid("remote@host");

        let msg = Box::new(DistMessage::PayloadExit {
            from: from.clone(),
            to: pid.clone(),
            reason: EtfTerm::Atom(ErlAtom::from_utf8(b"crash").unwrap()),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::SignalPushed { .. }));
    }

    // -----------------------------------------------------------------------
    // collect_dist_events tests (task #5 chunk 2)
    // -----------------------------------------------------------------------

    /// When the atom table is at its cap and a peer sends a `SEND` frame whose
    /// message payload contains a novel atom, `collect_dist_events` returns
    /// `Err(DistError::AtomCapExceeded)`.
    ///
    /// The caller (`PeerConnection::route_events`) must close the connection on
    /// this error, preventing the peer from exhausting the node's atom table.
    ///
    /// OTP reference: `external.c` `erts_atom_put` returns THE_NON_VALUE when
    /// the atom table is full; `erts_dist_command/3` tears down the connection.
    #[test]
    fn collect_dist_events_atom_cap_exceeded_returns_error() {
        use std::sync::Arc;

        use dreamvm_atom_table::AtomTable;
        use dreamvm_resources::DistInbox;
        use erly_etf::Term as EtfTerm;
        use erly_symbols::Atom as ErlAtom;

        // A tiny atom table with cap=1 and one pre-interned atom.
        // Any novel atom will exceed the cap.
        let at = Arc::new(AtomTable::new(1));
        at.intern("already_here").expect("first intern fits");

        let to_pid = ErlPid::new(ErlAtom::from_utf8(b"nonode@nohost").unwrap(), 1, 0, 0);

        // The message payload contains a novel atom -- this will hit the cap.
        let novel_atom = ErlAtom::from_utf8(b"totally_new_atom").unwrap();
        let msg = DistMessage::Send {
            to: to_pid,
            message: EtfTerm::Atom(novel_atom),
            trace_token: None,
        };

        let (tx, rx) = DistInbox::new();
        let result = collect_dist_events(&msg, &at, &tx, None, 0);
        drop(tx);
        drop(rx);

        assert!(
            matches!(result, Err(crate::error::DistError::AtomCapExceeded { .. })),
            "SEND with novel atom to a full atom table must return AtomCapExceeded, got: {result:?}"
        );
    }

    /// `SEND` on the wire pushes exactly one `DistEvent::Send` onto the inbox.
    ///
    /// Verifies the basic collect path: ETF conversion + strip_creation happen
    /// inside `collect_dist_events`, not in the caller. The inbox sender/receiver
    /// pair confirms the event arrives and carries the correct target pid (with
    /// creation stripped) and the decoded message term.
    #[test]
    fn collect_dist_events_pushes_send() {
        use dreamvm_resources::DistInbox;

        let at = atom_table();
        let pid = {
            let mut table = process_table(&at);
            // Spawn to get a valid local pid, then give it an EPMD creation so
            // we can verify strip_creation zeroes it back on collection.
            let raw = spawn_pid(&mut table);
            ErlPid::new(raw.node().clone(), raw.id(), raw.serial(), 7)
        };

        let msg = DistMessage::Send {
            to: pid.clone(),
            message: EtfTerm::Integer(42),
            trace_token: None,
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 0).unwrap();
        drop(tx);

        assert!(pushed, "SEND must push a DistEvent");

        let drained = rx.drain();
        assert_eq!(drained.len(), 1);
        match &drained[0] {
            dreamvm_resources::DistEvent::Send { to, msg: m, .. } => {
                // creation must be stripped to 0.
                assert_eq!(
                    to.inner().creation(),
                    0,
                    "strip_creation must zero creation"
                );
                assert_eq!(to.inner().id(), pid.id(), "pid id preserved");
                assert!(
                    matches!(m.view(), ReprView::Int(42)),
                    "message term must be Int(42)"
                );
            }
            other => panic!("expected DistEvent::Send, got {other:?}"),
        }
    }

    /// `EXIT` on the wire pushes `DistEvent::Exit` with a detached term reason,
    /// not an `ExitReason`. This keeps `DistEvent` at layer 5 while making its
    /// thread-transfer ownership explicit.
    ///
    /// Also confirms `link_exit` is set correctly for DOP_EXIT vs DOP_EXIT2:
    /// - `DOP_EXIT` (link-propagated) sets `link_exit = true`.
    /// - `DOP_EXIT2` (direct `exit/2`) sets `link_exit = false`.
    #[test]
    fn collect_dist_events_pushes_exit_with_term_reason() {
        use dreamvm_resources::DistEvent;
        use dreamvm_resources::DistInbox;

        let at = atom_table();
        let to_pid = make_erl_pid("nonode@nohost");
        let from_pid = make_erl_pid("remote@host");

        // DOP_EXIT -> link_exit = true, detached term reason (not ExitReason).
        let msg_link = DistMessage::Exit {
            from: from_pid.clone(),
            to: to_pid.clone(),
            reason: EtfTerm::Atom(ErlAtom::from_utf8(b"shutdown").unwrap()),
            trace_token: None,
        };
        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg_link, &at, &tx, None, 0).unwrap();
        drop(tx);
        assert!(pushed);
        let events = rx.drain();
        match &events[0] {
            DistEvent::Exit {
                link_exit: true,
                reason,
                ..
            } => {
                // Reason must hold the term atom `shutdown`, not ExitReason.
                assert!(
                    matches!(reason.view(), ReprView::Atom(_)),
                    "exit reason must be a detached term atom"
                );
            }
            other => panic!("DOP_EXIT must push Exit{{link_exit:true}}; got {other:?}"),
        }

        // DOP_EXIT2 -> link_exit = false.
        let msg_direct = DistMessage::Exit2 {
            from: from_pid.clone(),
            to: to_pid.clone(),
            reason: EtfTerm::Atom(ErlAtom::from_utf8(b"kill").unwrap()),
            trace_token: None,
        };
        let (tx2, rx2) = DistInbox::new();
        let _ = collect_dist_events(&msg_direct, &at, &tx2, None, 0);
        drop(tx2);
        let events2 = rx2.drain();
        assert!(
            matches!(
                &events2[0],
                DistEvent::Exit {
                    link_exit: false,
                    ..
                }
            ),
            "DOP_EXIT2 must push Exit{{link_exit:false}}"
        );
    }

    // -----------------------------------------------------------------------
    // S3 audit: no double strip_creation in apply_events_to_table
    // -----------------------------------------------------------------------

    /// `apply_events_to_table` must NOT re-strip creation on pids that were
    /// already stripped by `collect_dist_events`.
    ///
    /// Invariant: `collect_dist_events` zeroes creation on all pid-bearing
    /// `DistEvent` fields at collect time. `apply_events_to_table` receives
    /// pre-stripped pids and must call `.into_inner()` directly, never
    /// `strip_creation(...)`.
    ///
    /// This test constructs a `DistEvent::Send` with a pre-stripped pid
    /// (creation = 0), delivers it via `apply_events_to_table`, and confirms
    /// the message lands in the process's mailbox -- proving the apply side
    /// looks up by the already-correct key without a re-strip that would
    /// corrupt a creation != 0 pid (local pids always have creation = 0, so
    /// a re-strip is a no-op on valid data; the test verifies the path works
    /// correctly, and the S3 fix ensures the strip contract is single-point).
    #[test]
    fn apply_events_to_table_does_not_double_strip() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::Pid as DreamPid;

        let at = atom_table();
        let mut table = process_table(&at);
        let raw_pid = spawn_pid(&mut table);

        // Simulate what collect_dist_events produces: a pid with creation=0
        // (already stripped). Wrap it as a DreamPid for the DistEvent field.
        let stripped_pid = ErlPid::new(raw_pid.node().clone(), raw_pid.id(), raw_pid.serial(), 0);
        let dream_pid = DreamPid::new(stripped_pid.clone());

        let event = DistEvent::Send {
            to: dream_pid,
            msg: off(dreamvm_term::Term::int(77)),
            trace_token: None,
        };

        let outcome = apply_events_to_table(vec![event], &mut table, &at);
        assert!(outcome.replies.is_empty(), "Send should produce no replies");
        assert_eq!(
            outcome.delivered, 1,
            "live-pid Send must count toward delivered"
        );

        let proc = table.get(&raw_pid).unwrap();
        assert_eq!(
            proc.inbox.message_len(),
            1,
            "apply_events_to_table must deliver to the process using the pre-stripped pid"
        );
    }

    // -----------------------------------------------------------------------
    // S4 audit: REG_SEND etf decode deferred until after name resolution
    // -----------------------------------------------------------------------

    /// Hostile REG_SEND to a non-existent registered name must NOT intern atoms
    /// from the message payload.
    ///
    /// A remote peer sending REG_SEND with `to_name = "nonexistent"` and a
    /// message payload containing fresh atoms should not cause those atoms to
    /// be interned in the local atom table. The collect path defers ETF->DREAM
    /// conversion until after the name resolves; if the name is unknown, the
    /// event is dropped before any atom interning occurs.
    #[test]
    fn reg_send_to_nonexistent_name_does_not_intern_payload_atoms() {
        use dreamvm_resources::DistInbox;

        let at = atom_table();
        let from = make_erl_pid("sender@host");

        // A fresh atom name that has never been interned on this node.
        let fresh_name = ErlAtom::from_utf8(b"totally_fresh_proc_name_xyz").unwrap();
        // A message payload containing another fresh atom.
        let payload_atom = ErlAtom::from_utf8(b"hostile_fresh_payload_atom_abc").unwrap();

        // Confirm neither name nor payload atom is in the atom table before.
        assert!(
            at.by_name(fresh_name.as_str()).is_none(),
            "fresh name must not be pre-interned"
        );
        assert!(
            at.by_name(payload_atom.as_str()).is_none(),
            "payload atom must not be pre-interned"
        );

        let msg = DistMessage::RegSend {
            from,
            to_name: fresh_name.clone(),
            message: EtfTerm::Atom(payload_atom.clone()),
            trace_token: None,
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 0).unwrap();
        drop(tx);

        // The event must be dropped (name not in atom table -> can't resolve).
        assert!(
            !pushed,
            "REG_SEND to unknown name must not push a DistEvent"
        );
        assert!(
            rx.drain().is_empty(),
            "inbox must remain empty for unknown name"
        );

        // The payload atom must NOT have been interned by the collect path.
        assert!(
            at.by_name(payload_atom.as_str()).is_none(),
            "payload atoms from a hostile REG_SEND must not be interned before name resolution"
        );
    }

    // -----------------------------------------------------------------------
    // S1 audit: apply_events_to_table.delivered accounts only observable effects
    // -----------------------------------------------------------------------

    /// `Send` to a dead pid does NOT count toward `delivered`.
    ///
    /// Mirrors legacy `RouteOutcome::Dropped` accounting in `route_message`:
    /// a silent drop must not inflate the `routed` metric in `route_events`.
    #[test]
    fn apply_send_to_dead_pid_does_not_count_as_delivered() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::Pid as DreamPid;

        let at = atom_table();
        let mut table = process_table(&at);
        let dead = make_erl_pid("nonode@nohost");

        let event = DistEvent::Send {
            to: DreamPid::new(dead),
            msg: off(dreamvm_term::Term::int(99)),
            trace_token: None,
        };

        let outcome = apply_events_to_table(vec![event], &mut table, &at);
        assert!(outcome.replies.is_empty());
        assert_eq!(
            outcome.delivered, 0,
            "dead-pid Send must not count toward delivered"
        );
    }

    /// `RegSend` to an unregistered name does NOT count toward `delivered`.
    #[test]
    fn apply_reg_send_to_unregistered_name_does_not_count() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let mut table = process_table(&at);
        // Intern the name so `by_name` succeeds; but do NOT register a pid
        // under it -- `whereis_name` then returns None.
        let _ = at.intern("unbound_name").unwrap();

        let event = DistEvent::RegSend {
            to_name: "unbound_name".to_string(),
            msg: off(dreamvm_term::Term::int(11)),
            trace_token: None,
        };

        let outcome = apply_events_to_table(vec![event], &mut table, &at);
        assert_eq!(
            outcome.delivered, 0,
            "RegSend with unresolved name must not count toward delivered"
        );
    }

    /// `MonitorP` against a dead pid synthesises a `noproc` reply AND counts
    /// the reply as delivered (mirrors legacy `RouteOutcome::ReplyOnly`).
    #[test]
    fn apply_monitor_p_noproc_reply_counts_as_delivered() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

        let at = atom_table();
        let mut table = process_table(&at);
        let dead = make_erl_pid("nonode@nohost");
        let watcher = make_erl_pid("remote@host");
        let ref_ = make_erl_ref(99);

        let event = DistEvent::MonitorP {
            to: DreamPid::new(dead),
            ref_: DreamRef::new(ref_),
            by: DreamPid::new(watcher),
        };

        let outcome = apply_events_to_table(vec![event], &mut table, &at);
        assert_eq!(
            outcome.replies.len(),
            1,
            "MonitorP to dead pid must produce a noproc reply"
        );
        assert!(
            matches!(&outcome.replies[0], DistMessage::MonitorPExit { .. }),
            "reply must be MONITOR_P_EXIT"
        );
        assert_eq!(
            outcome.delivered, 1,
            "noproc reply IS the observable effect; counts toward delivered"
        );
    }

    /// `MonitorPName` against an unregistered name synthesises a `noproc` reply
    /// whose `from` (watched) slot is the *name atom* -- not the watcher pid.
    /// The receiving node delivers the immediate `DOWN` as `{Name, Node}`, so
    /// the wire `Watched` field must carry the monitored name.
    ///
    /// OTP `dist.c:2367-2408` + wire shape `dist.c:1494-1516`.
    #[test]
    fn apply_monitor_p_name_noproc_reply_uses_name_as_watched() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

        let at = atom_table();
        let mut table = process_table(&at);
        let watcher = make_erl_pid("remote@host");
        let ref_ = make_erl_ref(123);

        let event = DistEvent::MonitorPName {
            name: "absent_name".to_string(),
            ref_: DreamRef::new(ref_),
            by: DreamPid::new(watcher.clone()),
        };

        let outcome = apply_events_to_table(vec![event], &mut table, &at);
        assert_eq!(outcome.replies.len(), 1, "expected one noproc reply");
        match &outcome.replies[0] {
            DistMessage::MonitorPExit { from, to, .. } => {
                assert_eq!(
                    *from,
                    MonitorTarget::Name(ErlAtom::from_utf8(b"absent_name").unwrap()),
                    "noproc reply `from` must be the watched name atom"
                );
                assert_eq!(*to, watcher, "noproc reply `to` must be the remote watcher");
            }
            other => panic!("expected MONITOR_P_EXIT; got {other:?}"),
        }
    }

    /// `DemonitorP` against a live local pid removes the monitor AND counts as
    /// delivered (mirrors legacy `RouteOutcome::MonitorRemoved`).
    #[test]
    fn apply_demonitor_p_removes_and_counts() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

        let at = atom_table();
        let mut table = process_table(&at);
        let watched = spawn_pid(&mut table);
        let watcher = make_erl_pid("watcher@host");
        let ref_ = make_erl_ref(123);

        // Pre-record the inbound monitor as the MonitorP path would.
        table
            .get_mut(&watched)
            .unwrap()
            .rare_mut()
            .monitors_in
            .insert(ref_.clone(), watcher);

        let event = DistEvent::DemonitorP {
            to: DreamPid::new(watched.clone()),
            ref_: DreamRef::new(ref_.clone()),
        };

        let outcome = apply_events_to_table(vec![event], &mut table, &at);
        assert_eq!(outcome.delivered, 1, "DemonitorP on live pid counts");
        assert!(
            !table
                .get(&watched)
                .unwrap()
                .rare_opt()
                .is_some_and(|r| r.monitors_in.contains_key(&ref_)),
            "monitor entry must be removed"
        );
    }

    /// End-to-end: a cross-node DEMONITOR_P whose ref was minted creation-0
    /// locally, stamped with the EPMD creation on the way out, and bounced back
    /// by the peer, removes the local `monitors_in` entry once collect +
    /// apply run. This is the cross-node demonitor-via-bounced-ref path the
    /// chunk targets: before normalization the wire ref (creation N) missed the
    /// creation-0 key and the monitor leaked.
    #[test]
    fn collect_then_apply_demonitor_p_removes_via_wire_round_tripped_ref() {
        use dreamvm_resources::DistInbox;

        let at = atom_table();
        let mut table = process_table(&at);
        let watched = spawn_pid(&mut table);
        let watcher = make_erl_pid("watcher@host");

        // The monitor was recorded keyed on the creation-0 mint shape (what
        // `fresh_ref` produces and `monitors_in` stores).
        let minted_ref = ErlRef::new(watched.node().clone(), 0, &[321]).unwrap();
        table
            .get_mut(&watched)
            .unwrap()
            .rare_mut()
            .monitors_in
            .insert(minted_ref.clone(), watcher);

        // The peer bounces back the ref it received -- node stamped to the live
        // identity, creation stamped to the EPMD value 7, watched pid likewise
        // carrying the live creation.
        let watched_wire = ErlPid::new(watched.node().clone(), watched.id(), watched.serial(), 7);
        let wire_ref = ErlRef::new(watched.node().clone(), 7, &[321]).unwrap();

        let msg = DistMessage::DemonitorP {
            from: make_erl_pid("watcher@host"),
            to: MonitorTarget::Pid(watched_wire),
            ref_: wire_ref,
        };

        let (tx, rx) = DistInbox::new();
        assert!(collect_dist_events(&msg, &at, &tx, None, 7).unwrap());
        drop(tx);

        let outcome = apply_events_to_table(rx.drain(), &mut table, &at);
        assert_eq!(
            outcome.delivered, 1,
            "the bounced-ref demonitor must resolve and remove the monitor"
        );
        assert!(
            !table
                .get(&watched)
                .unwrap()
                .rare_opt()
                .is_some_and(|r| r.monitors_in.contains_key(&minted_ref)),
            "the creation-0 monitor entry must be removed by the wire-ref demonitor"
        );
    }

    /// End-to-end: a cross-node ALIAS_SEND whose alias ref was minted
    /// creation-0 and bounced back stamped delivers to the alias owner. Before
    /// normalization the wire alias ref (creation N) missed the creation-0
    /// `alias_table` key and the message was silently dropped.
    #[test]
    fn collect_then_apply_alias_send_delivers_via_wire_round_tripped_ref() {
        use dreamvm_resources::DistInbox;

        let at = atom_table();
        let mut table = process_table(&at);
        let owner = spawn_pid(&mut table);

        // The alias was registered keyed on the creation-0 mint shape.
        let minted_alias = ErlRef::new(owner.node().clone(), 0, &[654]).unwrap();
        table.insert_alias(minted_alias.clone(), owner.clone());

        // The peer bounces back the alias ref stamped with the EPMD creation.
        let wire_alias = ErlRef::new(owner.node().clone(), 7, &[654]).unwrap();

        let msg = DistMessage::AliasSend {
            from: make_erl_pid("sender@host"),
            alias: wire_alias,
            message: EtfTerm::Integer(7),
            trace_token: None,
        };

        let (tx, rx) = DistInbox::new();
        assert!(collect_dist_events(&msg, &at, &tx, None, 7).unwrap());
        drop(tx);

        let outcome = apply_events_to_table(rx.drain(), &mut table, &at);
        assert_eq!(
            outcome.delivered, 1,
            "the bounced-ref alias send must resolve the owner and deliver"
        );
    }

    /// `DemonitorP` against a dead pid does NOT count (no-op per OTP).
    #[test]
    fn apply_demonitor_p_to_dead_pid_does_not_count() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

        let at = atom_table();
        let mut table = process_table(&at);
        let dead = make_erl_pid("nonode@nohost");
        let ref_ = make_erl_ref(7);

        let event = DistEvent::DemonitorP {
            to: DreamPid::new(dead),
            ref_: DreamRef::new(ref_),
        };

        let outcome = apply_events_to_table(vec![event], &mut table, &at);
        assert_eq!(outcome.delivered, 0);
    }

    // -----------------------------------------------------------------------
    // S2 audit: term_to_exit_reason / etf_term_to_exit_reason parity
    // -----------------------------------------------------------------------

    /// Verifies the two exit-reason converters agree on the representative
    /// shapes that flow through DREAM at runtime. The chunk-2 split kept the
    /// legacy `etf_term_to_exit_reason` (used by `route_message`) while
    /// introducing `term_to_exit_reason` for the `DistEvent::Exit` apply
    /// path. They should produce the SAME `ExitReason` for the same input;
    /// drift between them is a silent BEAM-compat hazard.
    ///
    /// The mapping rule is identical: atom `kill` -> `ExitReason::Kill`,
    /// atom `normal` -> `ExitReason::Normal`, anything else ->
    /// `ExitReason::Abnormal(term)`.
    #[test]
    fn exit_reason_converters_agree_on_shapes() {
        use dreamvm_etf::etf_to_dream;

        let at = atom_table();

        // Representative cases. `kill` and `normal` are the only two atoms with
        // dedicated variants; everything else maps to `Abnormal`.
        let cases = vec![
            EtfTerm::Atom(ErlAtom::from_utf8(b"kill").unwrap()),
            EtfTerm::Atom(ErlAtom::from_utf8(b"normal").unwrap()),
            EtfTerm::Atom(ErlAtom::from_utf8(b"shutdown").unwrap()),
            EtfTerm::Atom(ErlAtom::from_utf8(b"noproc").unwrap()),
            EtfTerm::Integer(42),
        ];

        let peer = make_erl_pid("nonode@nohost");
        for case in cases {
            let etf_reason = etf_term_to_exit_reason(&case, &at, &peer);
            let dream_term = etf_to_dream(&case, &at).expect("representative shapes decode");
            let term_reason = term_to_exit_reason(dream_term);
            // The Kill / Normal arms have no payload; Abnormal carries the
            // decoded term. Compare discriminants and (for Abnormal) the term
            // structure via debug formatting (Term is not PartialEq).
            match (&etf_reason, &term_reason) {
                (ExitReason::Kill, ExitReason::Kill) => {}
                (ExitReason::Normal, ExitReason::Normal) => {}
                (ExitReason::Abnormal(a), ExitReason::Abnormal(b)) => {
                    assert_eq!(
                        format!("{a:?}"),
                        format!("{b:?}"),
                        "Abnormal payloads must match for input {case:?}"
                    );
                }
                _ => panic!(
                    "exit-reason converter parity violated for {case:?}: \
                     etf={etf_reason:?} dream={term_reason:?}"
                ),
            }
        }
    }

    // -----------------------------------------------------------------------
    // collect_dist_events per-arm coverage (task #5 chunk 2 audit T2)
    // -----------------------------------------------------------------------
    //
    // The existing collect tests cover SEND (pushes DistEvent::Send) and
    // EXIT/EXIT2 (link_exit true/false).  The S4 audit test covers REG_SEND
    // with an unknown name (does not intern payload atoms).  These tests close
    // the remaining gaps: REG_SEND with a known name, LINK, UNLINK_ID,
    // MONITOR_P (pid target), MONITOR_P (name target -> returns false),
    // DEMONITOR_P, and MONITOR_P_EXIT.

    /// `REG_SEND` to a name that has been interned locally pushes a
    /// `DistEvent::RegSend` with `to_name` as an owned `String`.
    ///
    /// The collect path uses `atom_table.by_name` as a cheap read-only pre-
    /// filter; if the name IS in the atom table it proceeds with ETF decode
    /// and pushes the event.  Full name registration is not required here --
    /// that is resolved by the apply path.
    #[test]
    fn collect_reg_send_known_name_pushes_reg_send_event() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let at = atom_table();
        // Intern the name so `by_name` succeeds (no need to register a pid).
        at.intern("target_service").unwrap();
        let from = make_erl_pid("sender@host");

        let msg = DistMessage::RegSend {
            from,
            to_name: ErlAtom::from_utf8(b"target_service").unwrap(),
            message: EtfTerm::Integer(55),
            trace_token: None,
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 0).unwrap();
        drop(tx);

        assert!(pushed, "REG_SEND with known name must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::RegSend { to_name, .. } => {
                assert_eq!(
                    to_name, "target_service",
                    "to_name must match the interned name"
                );
            }
            other => panic!("expected DistEvent::RegSend; got {other:?}"),
        }
    }

    /// `LINK` on the wire pushes a `DistEvent::Link` with creation stripped
    /// from the `to` pid.
    ///
    /// OTP: `dist.c case DOP_LINK` -- `erts_proc_sig_send_link`.
    /// The local pid (`to`) carries the EPMD creation; `strip_creation`
    /// zeroes it at collect time so the scheduler's process-table lookup
    /// uses the canonical key.
    #[test]
    fn collect_link_pushes_link_event_with_stripped_creation() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let at = atom_table();
        let mut table = process_table(&at);
        let raw_pid = spawn_pid(&mut table);

        // Give `to` an EPMD creation != 0 to verify strip_creation fires.
        let to_with_creation =
            ErlPid::new(raw_pid.node().clone(), raw_pid.id(), raw_pid.serial(), 7);
        let from = make_erl_pid("remote@host");

        let msg = DistMessage::Link {
            from: from.clone(),
            to: to_with_creation.clone(),
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 0).unwrap();
        drop(tx);

        assert!(pushed, "LINK must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::Link { to, from: f } => {
                assert_eq!(
                    to.inner().creation(),
                    0,
                    "strip_creation must zero creation"
                );
                assert_eq!(to.inner().id(), raw_pid.id(), "pid id preserved");
                assert_eq!(f.inner(), &from, "from pid preserved");
            }
            other => panic!("expected DistEvent::Link; got {other:?}"),
        }
    }

    /// `UNLINK_ID` on the wire pushes a `DistEvent::Unlink` with the correct
    /// `id`, and `to` pid creation stripped.
    ///
    /// OTP `dist.c:2283-2311`: `UNLINK_ID` carries a correlation `id` used
    /// by the ack protocol.
    #[test]
    fn collect_unlink_id_pushes_unlink_event_with_id() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let at = atom_table();
        let mut table = process_table(&at);
        let raw_pid = spawn_pid(&mut table);

        let to_with_creation =
            ErlPid::new(raw_pid.node().clone(), raw_pid.id(), raw_pid.serial(), 5);
        let from = make_erl_pid("remote@host");

        let msg = DistMessage::UnlinkId {
            id: 42,
            from: from.clone(),
            to: to_with_creation,
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 0).unwrap();
        drop(tx);

        assert!(pushed, "UNLINK_ID must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::Unlink { to, from: f, id } => {
                assert_eq!(*id, 42, "correlation id must be preserved");
                assert_eq!(
                    to.inner().creation(),
                    0,
                    "strip_creation must zero creation"
                );
                assert_eq!(f.inner(), &from, "from pid preserved");
            }
            other => panic!("expected DistEvent::Unlink; got {other:?}"),
        }
    }

    /// `MONITOR_P` with a pid target pushes a `DistEvent::MonitorP` with
    /// creation stripped from the target `to` pid.
    ///
    /// OTP `dist.c case DOP_MONITOR_P` (line 2340).
    #[test]
    fn collect_monitor_p_pid_target_pushes_monitor_p_event() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let at = atom_table();
        let mut table = process_table(&at);
        let raw_pid = spawn_pid(&mut table);

        // EPMD creation != 0 on the target pid to verify strip.
        let target_with_creation =
            ErlPid::new(raw_pid.node().clone(), raw_pid.id(), raw_pid.serial(), 3);
        let watcher = make_erl_pid("watcher@host");
        let ref_ = make_erl_ref(55);

        let msg = DistMessage::MonitorP {
            from: watcher.clone(),
            to: MonitorTarget::Pid(target_with_creation),
            ref_: ref_.clone(),
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 0).unwrap();
        drop(tx);

        assert!(pushed, "MONITOR_P with pid target must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::MonitorP { to, ref_: r, by } => {
                assert_eq!(
                    to.inner().creation(),
                    0,
                    "strip_creation must zero creation"
                );
                assert_eq!(to.inner().id(), raw_pid.id(), "pid id preserved");
                assert_eq!(r.inner(), &ref_, "monitor ref preserved");
                assert_eq!(by.inner(), &watcher, "watcher pid preserved");
            }
            other => panic!("expected DistEvent::MonitorP; got {other:?}"),
        }
    }

    /// `MONITOR_P` with a name target pushes a `DistEvent::MonitorPName`.
    ///
    /// Name-targeted monitors are forwarded as `MonitorPName` for the
    /// scheduler to resolve (collect_dist_events has no ProcessTable).
    ///
    /// OTP `dist.c:2375-2378`: `is_atom(watched)` branch.
    #[test]
    fn collect_monitor_p_name_target_pushes_monitor_p_name_event() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let at = atom_table();
        let watcher = make_erl_pid("watcher@host");
        let ref_ = make_erl_ref(56);

        let msg = DistMessage::MonitorP {
            from: watcher.clone(),
            to: MonitorTarget::Name(ErlAtom::from_utf8(b"some_name").unwrap()),
            ref_: ref_.clone(),
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 0).unwrap();
        drop(tx);

        assert!(pushed, "MONITOR_P with name target must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::MonitorPName { name, ref_: r, by } => {
                assert_eq!(name, "some_name", "name string preserved");
                assert_eq!(r.inner(), &ref_, "monitor ref preserved");
                assert_eq!(by.inner(), &watcher, "watcher pid preserved");
            }
            other => panic!("expected DistEvent::MonitorPName; got {other:?}"),
        }
    }

    /// `DEMONITOR_P` with a pid target pushes a `DistEvent::DemonitorP` with
    /// creation stripped from the `to` pid.
    ///
    /// OTP `dist.c:2433-2434` (case DOP_DEMONITOR_P).
    #[test]
    fn collect_demonitor_p_pid_target_pushes_demonitor_p_event() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let at = atom_table();
        let mut table = process_table(&at);
        let raw_pid = spawn_pid(&mut table);

        let watched_with_creation =
            ErlPid::new(raw_pid.node().clone(), raw_pid.id(), raw_pid.serial(), 9);
        let watcher = make_erl_pid("watcher@host");
        let ref_ = make_erl_ref(64);

        let msg = DistMessage::DemonitorP {
            from: watcher,
            to: MonitorTarget::Pid(watched_with_creation),
            ref_: ref_.clone(),
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 0).unwrap();
        drop(tx);

        assert!(pushed, "DEMONITOR_P with pid target must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::DemonitorP { to, ref_: r } => {
                assert_eq!(
                    to.inner().creation(),
                    0,
                    "strip_creation must zero creation"
                );
                assert_eq!(to.inner().id(), raw_pid.id(), "pid id preserved");
                assert_eq!(r.inner(), &ref_, "monitor ref preserved");
            }
            other => panic!("expected DistEvent::DemonitorP; got {other:?}"),
        }
    }

    /// `DEMONITOR_P` with a name target pushes a `DistEvent::DemonitorPName`
    /// carrying the name + ref for the scheduler drain to resolve and remove --
    /// symmetric with the `MONITOR_P` name-target -> `MonitorPName` path.
    ///
    /// OTP `dist.c:2440-2456`: `is_atom(watched)` looks up the name-keyed
    /// monitor by ref and deletes it.
    #[test]
    fn collect_demonitor_p_name_target_pushes_demonitor_p_name_event() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let at = atom_table();
        let watcher = make_erl_pid("watcher@host");
        let ref_ = make_erl_ref(65);

        let msg = DistMessage::DemonitorP {
            from: watcher,
            to: MonitorTarget::Name(ErlAtom::from_utf8(b"some_name").unwrap()),
            ref_: ref_.clone(),
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 0).unwrap();
        drop(tx);

        assert!(pushed, "DEMONITOR_P with name target must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::DemonitorPName { name, ref_: r } => {
                assert_eq!(name, "some_name", "name string preserved");
                assert_eq!(r.inner(), &ref_, "monitor ref preserved");
            }
            other => panic!("expected DistEvent::DemonitorPName; got {other:?}"),
        }
    }

    /// ALTACT_SIG_SEND with is_exit=true + Name target pushes a
    /// `DistEvent::RegExit` carrying the name + sender + reason for the
    /// scheduler drain to resolve (no ProcessTable in the collect path).
    ///
    /// OTP: dist.c:2654-2683 (NAME flag -> whereis; EXIT flag ->
    /// erts_proc_sig_send_dist_exit).
    #[test]
    fn collect_altact_name_exit_pushes_reg_exit_event() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let at = atom_table();
        let sender = make_erl_pid("sender@host");

        let msg = DistMessage::AltactSigSend {
            from: sender.clone(),
            to: AltactTarget::Name(ErlAtom::from_utf8(b"myserver").unwrap()),
            is_exit: true,
            prio: false,
            payload: EtfTerm::Atom(ErlAtom::from_utf8(b"shutdown").unwrap()),
            trace_token: None,
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 0).unwrap();
        drop(tx);

        assert!(pushed, "ALTACT name-exit must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::RegExit { name, from, reason } => {
                assert_eq!(name, "myserver", "name preserved");
                assert_eq!(from.inner(), &sender, "sender pid preserved");
                assert!(
                    matches!(reason.view(), ReprView::Atom(a) if a.atom().as_str() == "shutdown"),
                    "reason term preserved as the shutdown atom"
                );
            }
            other => panic!("expected DistEvent::RegExit; got {other:?}"),
        }
    }

    /// ALTACT_SIG_SEND with is_exit=true + Alias target pushes a
    /// `DistEvent::AliasExit` carrying the alias ref + sender + reason.
    ///
    /// OTP: dist.c:2649-2683 (ALIAS flag keeps `to` a ref; EXIT flag ->
    /// erts_proc_sig_send_dist_exit resolves the alias owner).
    #[test]
    fn collect_altact_alias_exit_pushes_alias_exit_event() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let at = atom_table();
        let sender = make_erl_pid("sender@host");
        let alias_ref = make_erl_ref(55);

        let msg = DistMessage::AltactSigSend {
            from: sender.clone(),
            to: AltactTarget::Alias(alias_ref.clone()),
            is_exit: true,
            prio: false,
            payload: EtfTerm::Atom(ErlAtom::from_utf8(b"kill").unwrap()),
            trace_token: None,
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 0).unwrap();
        drop(tx);

        assert!(pushed, "ALTACT alias-exit must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::AliasExit {
                alias,
                from,
                reason,
                priority,
            } => {
                assert_eq!(alias.inner(), &alias_ref, "alias ref preserved");
                assert_eq!(from.inner(), &sender, "sender pid preserved");
                assert!(
                    matches!(reason.view(), ReprView::Atom(a) if a.atom().as_str() == "kill"),
                    "reason term preserved as the kill atom"
                );
                assert!(!priority, "prio:false wire flag maps to priority=false");
            }
            other => panic!("expected DistEvent::AliasExit; got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // Cross-node demonitor / alias ref-creation round-trip (this chunk)
    // -----------------------------------------------------------------------
    //
    // DREAM mints monitor/alias/make_ref refs creation-0 via `fresh_ref`, and
    // `monitors_in` / `alias_table` key on that exact (node, creation=0, ids)
    // shape. On the wire-send path `LocalNodeIdentity::resolve` stamps the EPMD
    // creation onto a local ref; when a peer bounces that ref back in a
    // DOP_DEMONITOR_P, DOP_ALIAS_SEND, or an ALTACT alias-exit, the inbound ref
    // carries the EPMD creation (e.g. 9), so a lookup keyed on the wire ref
    // MISSES the creation-0 entry -- exactly the timer-ref bug.
    //
    // OTP harmonises this at decode: `dec_is_this_node` (`external.c:3107`)
    // accepts an inbound ref as *internal* iff `sysname == this_node &&
    // creation == this_node->creation` (or the INTERNAL_LOCAL_SYSNAME sentinel),
    // and `make_internal_ref` then drops the creation so the internal
    // monitor/alias tree (`erts_monitor_tree_lookup`, `dist.c:2444`) keys on the
    // ids alone. DREAM performs the equivalent normalization at the collect
    // boundary -- the same place inbound pids are stripped -- via
    // `normalize_inbound_ref`. These tests drive the boundary directly with a
    // wire-round-tripped ref and assert the pushed `DistEvent` carries the
    // canonical creation-0 key shape.

    /// A ref minted creation-0 locally, then stamped with the EPMD creation by
    /// `LocalNodeIdentity::resolve` on the way out -- the shape a peer bounces
    /// back. Node atom is the live node (matching `LocalNodeIdentity`'s stamp).
    fn wire_round_tripped_ref(local_node: &str, creation: u32, id: u32) -> ErlRef {
        let node = local_node.parse::<ErlAtom>().unwrap();
        ErlRef::new(node, creation, &[id]).expect("valid ref")
    }

    /// `DEMONITOR_P` (pid target) carrying a wire-round-tripped ref normalizes
    /// the ref to its creation-0 key shape so the downstream `monitors_in`
    /// removal hits. Before the fix the ref kept the EPMD creation and the
    /// removal missed -- a leaked monitor that fires a spurious DOWN on exit.
    #[test]
    fn collect_demonitor_p_normalizes_wire_round_tripped_ref() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let at = atom_table();
        let watched = make_erl_pid("nonode@nohost");
        let watcher = make_erl_pid("watcher@host");
        // local_creation = 7 (the current EPMD incarnation); the inbound ref was
        // stamped with creation 7 on the way out and bounced back.
        let wire_ref = wire_round_tripped_ref("dream@host", 7, 64);

        let msg = DistMessage::DemonitorP {
            from: watcher,
            to: MonitorTarget::Pid(watched),
            ref_: wire_ref.clone(),
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 7).unwrap();
        drop(tx);

        assert!(pushed, "DEMONITOR_P must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::DemonitorP { ref_: r, .. } => {
                assert_eq!(
                    r.inner().creation(),
                    0,
                    "wire ref creation must be normalized to the creation-0 key shape"
                );
                assert_eq!(r.inner().ids(), &[64], "ref id words preserved");
            }
            other => panic!("expected DistEvent::DemonitorP; got {other:?}"),
        }
    }

    /// `DEMONITOR_P` (name target) carrying a wire-round-tripped ref normalizes
    /// the ref before pushing `DemonitorPName`, so the scheduler drain's
    /// `monitors_in.remove` hits the creation-0 entry.
    #[test]
    fn collect_demonitor_p_name_normalizes_wire_round_tripped_ref() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let at = atom_table();
        let watcher = make_erl_pid("watcher@host");
        let wire_ref = wire_round_tripped_ref("dream@host", 7, 65);

        let msg = DistMessage::DemonitorP {
            from: watcher,
            to: MonitorTarget::Name(ErlAtom::from_utf8(b"named_server").unwrap()),
            ref_: wire_ref.clone(),
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 7).unwrap();
        drop(tx);

        assert!(pushed, "DEMONITOR_P name target must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::DemonitorPName { ref_: r, .. } => {
                assert_eq!(
                    r.inner().creation(),
                    0,
                    "wire ref creation must be normalized to the creation-0 key shape"
                );
                assert_eq!(r.inner().ids(), &[65], "ref id words preserved");
            }
            other => panic!("expected DistEvent::DemonitorPName; got {other:?}"),
        }
    }

    /// A monitor ref owned by another node stays external even when its
    /// creation happens to equal this node's creation. Creation values are
    /// scoped by node name; stripping on the number alone aliases incarnations.
    #[test]
    fn collect_demonitor_preserves_foreign_ref_with_equal_creation() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let at = atom_table();
        let watcher = make_erl_pid("origin@host");
        let wire_ref = wire_round_tripped_ref("origin@host", 7, 66);
        let local_node = ErlAtom::from_utf8(b"receiver@host").unwrap();
        let msg = DistMessage::DemonitorP {
            from: watcher,
            to: MonitorTarget::Name(ErlAtom::from_utf8(b"named_server").unwrap()),
            ref_: wire_ref.clone(),
        };

        let (tx, rx) = DistInbox::new();
        assert!(collect_dist_events(&msg, &at, &tx, Some(&local_node), 7).unwrap());
        drop(tx);

        assert!(matches!(
            rx.drain().as_slice(),
            [DistEvent::DemonitorPName { ref_, .. }] if ref_.inner() == &wire_ref
        ));
    }

    /// `DOP_ALIAS_SEND` carrying a wire-round-tripped alias ref normalizes the
    /// ref before pushing `AliasSend`, so the `alias_table` lookup hits the
    /// creation-0 key the alias was registered under.
    #[test]
    fn collect_alias_send_normalizes_wire_round_tripped_ref() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let at = atom_table();
        let sender = make_erl_pid("sender@host");
        let wire_ref = wire_round_tripped_ref("dream@host", 7, 88);

        let msg = DistMessage::AliasSend {
            from: sender,
            alias: wire_ref.clone(),
            message: EtfTerm::Integer(42),
            trace_token: None,
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 7).unwrap();
        drop(tx);

        assert!(pushed, "ALIAS_SEND must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::AliasSend { alias, .. } => {
                assert_eq!(
                    alias.inner().creation(),
                    0,
                    "wire alias ref creation must be normalized to the creation-0 key shape"
                );
                assert_eq!(alias.inner().ids(), &[88], "alias ref id words preserved");
            }
            other => panic!("expected DistEvent::AliasSend; got {other:?}"),
        }
    }

    /// EEP-76 residual (dist priority): an `ALTACT_SIG_SEND` (op 37) alias
    /// message carrying the PRIO flag decodes to `DistEvent::AliasSend` with
    /// `priority: true`, so the apply site can honour it (gated on the resolved
    /// alias being an active priority alias). An op-37 alias send WITHOUT the
    /// flag -- and the legacy `DOP_ALIAS_SEND` (op 33), which has no priority
    /// form -- decode to `priority: false`.
    #[test]
    fn collect_altact_alias_message_carries_priority_flag() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let at = atom_table();
        let sender = make_erl_pid("sender@host");
        let wire_ref = wire_round_tripped_ref("dream@host", 7, 88);

        // op 37, alias target, PRIO flag set.
        let prio_msg = DistMessage::AltactSigSend {
            from: sender.clone(),
            to: AltactTarget::Alias(wire_ref.clone()),
            is_exit: false,
            prio: true,
            payload: EtfTerm::Integer(42),
            trace_token: None,
        };
        let (tx, rx) = DistInbox::new();
        assert!(collect_dist_events(&prio_msg, &at, &tx, None, 7).unwrap());
        drop(tx);
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::AliasSend {
                alias, priority, ..
            } => {
                assert!(*priority, "PRIO flag must plumb through to DistEvent");
                assert_eq!(alias.inner().creation(), 0, "ref normalized to key shape");
                assert_eq!(alias.inner().ids(), &[88], "alias ref id words preserved");
            }
            other => panic!("expected DistEvent::AliasSend; got {other:?}"),
        }

        // op 37, alias target, PRIO flag CLEAR -> ordinary.
        let plain = DistMessage::AltactSigSend {
            from: sender,
            to: AltactTarget::Alias(wire_ref),
            is_exit: false,
            prio: false,
            payload: EtfTerm::Integer(42),
            trace_token: None,
        };
        let (tx, rx) = DistInbox::new();
        assert!(collect_dist_events(&plain, &at, &tx, None, 7).unwrap());
        drop(tx);
        let events = rx.drain();
        match &events[0] {
            DistEvent::AliasSend { priority, .. } => {
                assert!(!*priority, "no PRIO flag -> ordinary alias send")
            }
            other => panic!("expected DistEvent::AliasSend; got {other:?}"),
        }
    }

    /// ALTACT alias-targeted EXIT carrying a wire-round-tripped alias ref
    /// normalizes the ref before pushing `AliasExit`, so the drain's
    /// `alias_table` lookup resolves the owner.
    #[test]
    fn collect_altact_alias_exit_normalizes_wire_round_tripped_ref() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let at = atom_table();
        let sender = make_erl_pid("sender@host");
        let wire_ref = wire_round_tripped_ref("dream@host", 7, 99);

        let msg = DistMessage::AltactSigSend {
            from: sender,
            to: AltactTarget::Alias(wire_ref.clone()),
            is_exit: true,
            prio: false,
            payload: EtfTerm::Atom(ErlAtom::from_utf8(b"kill").unwrap()),
            trace_token: None,
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 7).unwrap();
        drop(tx);

        assert!(pushed, "ALTACT alias-exit must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::AliasExit { alias, .. } => {
                assert_eq!(
                    alias.inner().creation(),
                    0,
                    "wire alias ref creation must be normalized to the creation-0 key shape"
                );
                assert_eq!(alias.inner().ids(), &[99], "alias ref id words preserved");
            }
            other => panic!("expected DistEvent::AliasExit; got {other:?}"),
        }
    }

    /// A wire-round-tripped ref carrying a creation that does NOT match the
    /// current incarnation (a previous/future restart) is left unchanged -- it
    /// must NOT be force-normalized into the live creation-0 key shape, because
    /// it does not name a live local monitor/alias. OTP keeps such a ref
    /// *external* (`dec_is_this_node` rejects the mismatched creation), so the
    /// lookup misses, which is correct. This mirrors the timer-ref fix's
    /// stale-incarnation rejection.
    #[test]
    fn collect_demonitor_p_leaves_stale_incarnation_ref_unnormalized() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let at = atom_table();
        let watched = make_erl_pid("nonode@nohost");
        let watcher = make_erl_pid("watcher@host");
        // Inbound creation 3 while the current incarnation is 7: stale.
        let stale_ref = wire_round_tripped_ref("dream@host", 3, 64);

        let msg = DistMessage::DemonitorP {
            from: watcher,
            to: MonitorTarget::Pid(watched),
            ref_: stale_ref.clone(),
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 7).unwrap();
        drop(tx);

        assert!(pushed, "DEMONITOR_P still pushes (lookup miss is a no-op)");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::DemonitorP { ref_: r, .. } => {
                assert_eq!(
                    r.inner().creation(),
                    3,
                    "stale-incarnation ref must NOT be normalized to creation 0"
                );
            }
            other => panic!("expected DistEvent::DemonitorP; got {other:?}"),
        }
    }

    /// `MONITOR_P_EXIT` on the wire pushes a `DistEvent::MonitorPExit` with
    /// the exit reason as a raw DREAM `Term` (not `ExitReason`).
    ///
    /// The Q5 design choice: `DistEvent` stays at layer 5 by carrying raw
    /// `Term`s for exit reasons; the scheduler convert at the apply site.
    #[test]
    fn collect_monitor_p_exit_pushes_monitor_p_exit_event_with_raw_term_reason() {
        use dreamvm_resources::{DistEvent, DistInbox};
        use dreamvm_term::ReprView;

        let at = atom_table();
        let mut table = process_table(&at);
        let local_watcher = spawn_pid(&mut table);
        let remote_watched = make_erl_pid("remote@host");
        let ref_ = make_erl_ref(77);

        let msg = DistMessage::MonitorPExit {
            from: MonitorTarget::Pid(remote_watched.clone()),
            to: local_watcher.clone(),
            ref_: ref_.clone(),
            reason: EtfTerm::Atom(ErlAtom::from_utf8(b"normal").unwrap()),
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 0).unwrap();
        drop(tx);

        assert!(pushed, "MONITOR_P_EXIT must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::MonitorPExit {
                recipient,
                ref_: r,
                from,
                reason,
            } => {
                assert_eq!(
                    recipient,
                    &DistMonitorRecipient::Process(DreamPid::new(local_watcher.clone())),
                    "standalone collection keeps ordinary process delivery"
                );
                assert_eq!(r.inner(), &ref_, "monitor ref preserved");
                assert_eq!(
                    from,
                    &DistMonitorObject::Pid(DreamPid::new(remote_watched)),
                    "watched pid preserved"
                );
                // The reason must be a detached DREAM term (an atom here).
                assert!(
                    matches!(reason.view(), ReprView::Atom(_)),
                    "reason must be a detached term atom, not ExitReason"
                );
            }
            other => panic!("expected DistEvent::MonitorPExit; got {other:?}"),
        }
    }

    #[test]
    fn collect_monitor_p_exit_preserves_name_for_plain_and_payload_variants() {
        use dreamvm_resources::{DistEvent, DistInbox, DistMonitorObject};

        let at = atom_table();
        let watcher = make_erl_pid("dream@host");
        let ref_ = make_erl_ref(78);
        let name: ErlAtom = "worker".parse().unwrap();
        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"normal").unwrap());
        let messages = [
            DistMessage::MonitorPExit {
                from: MonitorTarget::Name(name.clone()),
                to: watcher.clone(),
                ref_: ref_.clone(),
                reason: reason.clone(),
            },
            DistMessage::PayloadMonitorPExit {
                from: MonitorTarget::Name(name.clone()),
                to: watcher,
                ref_,
                reason,
            },
        ];

        for message in messages {
            let (tx, rx) = DistInbox::new();
            assert!(collect_dist_events(&message, &at, &tx, None, 0).unwrap());
            drop(tx);
            let events = rx.drain();
            let [DistEvent::MonitorPExit { from, .. }] = events.as_slice() else {
                panic!("expected one monitor-exit event");
            };
            assert_eq!(from, &DistMonitorObject::Name("worker".to_owned()));
        }
    }

    #[test]
    fn collect_monitor_p_exit_preserves_channel_recipient_for_both_variants() {
        use dreamvm_resources::{DistEvent, DistInbox, DistMonitorRecipient};

        let at = atom_table();
        let watcher = make_erl_pid("dream@host");
        let target = make_erl_pid("remote@host");
        let ref_ = make_erl_ref(80);
        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"normal").unwrap());
        let messages = [
            DistMessage::MonitorPExit {
                from: MonitorTarget::Pid(target.clone()),
                to: watcher.clone(),
                ref_: ref_.clone(),
                reason: reason.clone(),
            },
            DistMessage::PayloadMonitorPExit {
                from: MonitorTarget::Pid(target),
                to: watcher,
                ref_,
                reason,
            },
        ];

        for message in messages {
            let canonical_ref = match &message {
                DistMessage::MonitorPExit { ref_, .. }
                | DistMessage::PayloadMonitorPExit { ref_, .. } => ref_.clone(),
                _ => unreachable!(),
            };
            let (tx, rx) = DistInbox::new();
            assert!(
                collect_dist_events_for_recipient(
                    &message,
                    &at,
                    &tx,
                    None,
                    0,
                    Some((canonical_ref, DistMonitorRecipient::ChannelAlias)),
                )
                .unwrap()
            );
            drop(tx);
            let events = rx.drain();
            assert!(matches!(
                events.as_slice(),
                [DistEvent::MonitorPExit {
                    recipient: DistMonitorRecipient::ChannelAlias,
                    ..
                }]
            ));
        }
    }

    #[test]
    fn legacy_router_delivers_name_monitor_exit_object_for_plain_and_payload() {
        use dreamvm_process::MonitorObject;

        let at = atom_table();
        let mut table = process_table(&at);
        let watcher = spawn_pid(&mut table);
        let ref_ = make_erl_ref(79);
        let placeholder = make_erl_pid("remote@host");
        let name_idx = at.intern("worker").unwrap();
        let node_idx = at.intern("remote@host").unwrap();
        let watcher_proc = table.get_mut(&watcher).unwrap();
        let rare = watcher_proc.rare_mut();
        rare.monitors_out.insert(ref_.clone(), placeholder);
        rare.name_monitors_out
            .insert(ref_.clone(), (name_idx.clone(), node_idx.clone()));

        let name: ErlAtom = "worker".parse().unwrap();
        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"normal").unwrap());
        for message in [
            DistMessage::MonitorPExit {
                from: MonitorTarget::Name(name.clone()),
                to: watcher.clone(),
                ref_: ref_.clone(),
                reason: reason.clone(),
            },
            DistMessage::PayloadMonitorPExit {
                from: MonitorTarget::Name(name.clone()),
                to: watcher.clone(),
                ref_: ref_.clone(),
                reason: reason.clone(),
            },
        ] {
            assert!(matches!(
                route_message(Box::new(message), &mut table, &at),
                RouteOutcome::SignalPushed { .. }
            ));
            let signal = table.get_mut(&watcher).unwrap().next_signal().unwrap();
            assert!(matches!(
                signal,
                Signal::Down {
                    object: MonitorObject::Name { name, node },
                    ..
                } if name == name_idx && node == node_idx
            ));
        }
    }

    // -----------------------------------------------------------------------
    // GROUP_LEADER tests
    // -----------------------------------------------------------------------

    /// `route_message` with `DOP_GROUP_LEADER` pushes `Signal::SetGroupLeader`
    /// onto the member's signal queue.
    ///
    /// OTP `dist.c:2871-2882`: the leader (`from`) and member (`to`) are both
    /// valid pids; `erts_proc_sig_send_group_leader(NULL, to, from, NIL)` is called.
    #[test]
    fn group_leader_pushes_set_group_leader_signal() {
        use dreamvm_process::signal_queue::Signal;

        let at = atom_table();
        let mut table = process_table(&at);
        let member = spawn_pid(&mut table);
        let leader = make_erl_pid("leader@host");

        let msg = Box::new(DistMessage::GroupLeader {
            from: leader.clone(),
            to: member.clone(),
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(
            matches!(outcome, RouteOutcome::SignalPushed { .. }),
            "GROUP_LEADER to a live local pid must push a signal; got {outcome:?}"
        );
        let proc = table.get_mut(&member).unwrap();
        match proc.next_signal() {
            Some(Signal::SetGroupLeader { new_leader }) => {
                assert_eq!(new_leader.inner(), &leader, "leader pid preserved");
            }
            other => panic!("expected Signal::SetGroupLeader; got {other:?}"),
        }
    }

    /// `collect_dist_events` pushes `DistEvent::SetGroupLeader` for a
    /// `DOP_GROUP_LEADER` message.
    #[test]
    fn collect_group_leader_pushes_set_group_leader_event() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let at = atom_table();
        let mut table = process_table(&at);
        let member = spawn_pid(&mut table);
        let leader = make_erl_pid("leader@host");

        let msg = DistMessage::GroupLeader {
            from: leader.clone(),
            to: member.clone(),
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 0).unwrap();
        drop(tx);

        assert!(pushed, "GROUP_LEADER must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::SetGroupLeader { to, leader: l } => {
                assert_eq!(to.inner().id(), member.id(), "member pid preserved");
                assert_eq!(l.inner(), &leader, "leader pid preserved");
            }
            other => panic!("expected DistEvent::SetGroupLeader; got {other:?}"),
        }
    }

    /// `route_message` with `DOP_GROUP_LEADER` to a dead pid is a silent drop.
    #[test]
    fn group_leader_to_dead_pid_is_dropped() {
        let at = atom_table();
        let mut table = process_table(&at);
        let dead_member = make_erl_pid("nonode@nohost");
        let leader = make_erl_pid("leader@host");

        let msg = Box::new(DistMessage::GroupLeader {
            from: leader,
            to: dead_member,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(
            matches!(outcome, RouteOutcome::Dropped),
            "GROUP_LEADER to dead pid must be Dropped; got {outcome:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Task #92: normalize_inbound_pid / stale-pid detection
    // -----------------------------------------------------------------------

    /// `normalize_inbound_pid` with `creation = 0` always accepts (pre-EPMD
    /// or already-stripped pid). The returned pid has creation = 0.
    #[test]
    fn normalize_inbound_pid_creation_zero_always_accepts() {
        let pid = ErlPid::new("dream@host".parse().unwrap(), 5, 0, 0);
        let result = normalize_inbound_pid(pid.clone(), 4);
        assert!(result.is_some(), "creation=0 must always be accepted");
        assert_eq!(
            result.unwrap().creation(),
            0,
            "already creation=0, unchanged"
        );
    }

    /// `normalize_inbound_pid` with `local_creation = 0` (unregistered VM)
    /// accepts any non-zero creation and strips it to 0.
    #[test]
    fn normalize_inbound_pid_local_creation_zero_accepts_any() {
        let pid = ErlPid::new("dream@host".parse().unwrap(), 5, 0, 7);
        let result = normalize_inbound_pid(pid.clone(), 0);
        assert!(
            result.is_some(),
            "unregistered VM (local_creation=0) must accept any incoming creation"
        );
        assert_eq!(
            result.unwrap().creation(),
            0,
            "accepted pid must have creation stripped to 0"
        );
    }

    /// `normalize_inbound_pid` accepts a pid whose creation matches the
    /// current local creation, stripping it to 0.
    ///
    /// This is the normal live case: the remote peer received a pid with
    /// the EPMD-assigned creation and is sending it back.
    #[test]
    fn normalize_inbound_pid_matching_creation_accepted_and_stripped() {
        let pid = ErlPid::new("dream@host".parse().unwrap(), 3, 1, 4);
        let result = normalize_inbound_pid(pid.clone(), 4);
        assert!(
            result.is_some(),
            "pid with creation matching local_creation must be accepted"
        );
        let stripped = result.unwrap();
        assert_eq!(stripped.creation(), 0, "accepted pid must be stripped to 0");
        assert_eq!(stripped.id(), pid.id(), "id preserved");
        assert_eq!(stripped.serial(), pid.serial(), "serial preserved");
    }

    /// `normalize_inbound_pid` rejects a pid whose creation differs from the
    /// current local creation. This is the stale-incarnation case: the peer
    /// holds a pid from before the last node restart.
    ///
    /// OTP analogue: `dec_is_this_node` in `external.c` treats a pid with the
    /// local sysname but a different creation as an *external* pid, never
    /// routing it to an internal process slot.
    #[test]
    fn normalize_inbound_pid_stale_creation_rejected() {
        // Current incarnation is creation=4; peer sends a pid with creation=3
        // (from the previous node incarnation).
        let stale_pid = ErlPid::new("dream@host".parse().unwrap(), 1, 0, 3);
        let result = normalize_inbound_pid(stale_pid, 4);
        assert!(
            result.is_none(),
            "pid with creation != local_creation must be rejected (stale incarnation)"
        );
    }

    /// A `SEND` for a stale pid is silently dropped at collect time.
    ///
    /// The stale pid (creation=1) arrives on a VM whose current incarnation
    /// is creation=2.  The message must not be delivered -- if it were, it
    /// could reach a newly-spawned process that coincidentally recycled the
    /// same id+serial as the pre-restart process.
    #[test]
    fn collect_send_to_stale_pid_is_dropped() {
        use dreamvm_resources::DistInbox;

        let at = atom_table();
        let mut table = process_table(&at);
        let raw = spawn_pid(&mut table);

        // Build a pid for this node with creation=1 (stale incarnation).
        // The VM's current incarnation is local_creation=2.
        let stale_pid = ErlPid::new(raw.node().clone(), raw.id(), raw.serial(), 1);

        let msg = DistMessage::Send {
            to: stale_pid,
            message: EtfTerm::Integer(42),
            trace_token: None,
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 2).unwrap(); // local_creation=2
        drop(tx);

        assert!(
            !pushed,
            "SEND to a stale pid (creation=1, local=2) must not push a DistEvent"
        );
        assert!(
            rx.drain().is_empty(),
            "inbox must remain empty for stale pid"
        );
    }

    /// A `SEND` for a live pid (matching creation) IS delivered.
    ///
    /// Symmetric counter-test to `collect_send_to_stale_pid_is_dropped`:
    /// the same id+serial with the CORRECT creation must be accepted.
    #[test]
    fn collect_send_to_live_pid_matching_creation_is_accepted() {
        use dreamvm_resources::DistInbox;

        let at = atom_table();
        let mut table = process_table(&at);
        let raw = spawn_pid(&mut table);

        // Build a pid stamped with the current EPMD creation (=2).
        let live_pid = ErlPid::new(raw.node().clone(), raw.id(), raw.serial(), 2);

        let msg = DistMessage::Send {
            to: live_pid.clone(),
            message: EtfTerm::Integer(77),
            trace_token: None,
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 2).unwrap(); // local_creation=2
        drop(tx);

        assert!(pushed, "SEND with matching creation must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1, "one event expected");
        match &events[0] {
            dreamvm_resources::DistEvent::Send { to, .. } => {
                assert_eq!(
                    to.inner().creation(),
                    0,
                    "accepted pid must have creation stripped to 0"
                );
                assert_eq!(to.inner().id(), raw.id(), "pid id preserved");
            }
            other => panic!("expected DistEvent::Send; got {other:?}"),
        }
    }

    /// A `SPAWN_REQUEST` whose arg list nests a THIS-NODE pid bearing the live
    /// EPMD creation -- the shape `erpc:call(N, M, F, [SelfPidThatCameFromN])`
    /// produces -- must have that pid's creation stripped back to `0` at the
    /// decode boundary, the same normalization SEND / REG_SEND payloads get.
    /// Without it the spawned worker's later `Pid ! Msg` / link / monitor
    /// against the arg pid would miss the creation-0 process-table key and
    /// silently drop (the erpc/SpawnRequest sibling of the RegSend/rex
    /// local-send creation-mismatch gap).
    #[test]
    fn collect_spawn_request_strips_nested_this_node_pid_creation() {
        use dreamvm_resources::DistInbox;

        let at = atom_table();
        let local_node = "n2@127.0.0.1".parse::<ErlAtom>().unwrap();
        let remote_from = ErlPid::new("n1@127.0.0.1".parse::<ErlAtom>().unwrap(), 3, 0, 9);

        // A this-node pid stamped with the live incarnation's EPMD creation
        // (=7), nested inside the spawn arg list.
        let wire_pid = ErlPid::new(local_node.clone(), 5, 0, 7);
        let arg_list = EtfTerm::List {
            elements: vec![EtfTerm::Pid(wire_pid)],
            tail: Box::new(EtfTerm::Nil),
        };

        let msg = DistMessage::SpawnRequest {
            request_id: make_erl_ref(1),
            from: remote_from.clone(),
            group_leader: remote_from,
            module: "m".parse::<ErlAtom>().unwrap(),
            function: "f".parse::<ErlAtom>().unwrap(),
            arity: 1,
            arg_list,
            options: Vec::new(),
            trace_token: None,
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, Some(&local_node), 7).unwrap();
        drop(tx);
        assert!(pushed, "SPAWN_REQUEST must push a DistEvent");

        let events = rx.drain();
        assert_eq!(events.len(), 1, "one SpawnRequest event expected");
        match &events[0] {
            dreamvm_resources::DistEvent::SpawnRequest { args, .. } => {
                let ReprView::Cons(head, _) = args.view() else {
                    panic!("spawn args must decode to a cons list, got {args:?}");
                };
                let ReprView::Pid(p) = head.view() else {
                    panic!("first spawn arg must be a pid, got {head:?}");
                };
                assert_eq!(
                    p.inner().creation(),
                    0,
                    "nested this-node pid must have creation stripped to 0"
                );
                assert_eq!(p.inner().id(), 5, "pid id preserved");
            }
            other => panic!("expected DistEvent::SpawnRequest; got {other:?}"),
        }
    }

    /// A genuinely-REMOTE pid nested in a `SPAWN_REQUEST` arg list keeps its
    /// creation -- only THIS-NODE pids are canonicalized; a foreign pid's
    /// creation is real dist identity and must never be rewritten.
    #[test]
    fn collect_spawn_request_preserves_remote_pid_creation() {
        use dreamvm_resources::DistInbox;

        let at = atom_table();
        let local_node = "n2@127.0.0.1".parse::<ErlAtom>().unwrap();
        let remote_from = ErlPid::new("n1@127.0.0.1".parse::<ErlAtom>().unwrap(), 3, 0, 9);

        // A pid owned by a DIFFERENT node, creation 9 -- foreign identity.
        let foreign_pid = ErlPid::new("n1@127.0.0.1".parse::<ErlAtom>().unwrap(), 8, 0, 9);
        let arg_list = EtfTerm::List {
            elements: vec![EtfTerm::Pid(foreign_pid)],
            tail: Box::new(EtfTerm::Nil),
        };

        let msg = DistMessage::SpawnRequest {
            request_id: make_erl_ref(2),
            from: remote_from.clone(),
            group_leader: remote_from,
            module: "m".parse::<ErlAtom>().unwrap(),
            function: "f".parse::<ErlAtom>().unwrap(),
            arity: 1,
            arg_list,
            options: Vec::new(),
            trace_token: None,
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, Some(&local_node), 7).unwrap();
        drop(tx);
        assert!(pushed, "SPAWN_REQUEST must push a DistEvent");

        let events = rx.drain();
        match &events[0] {
            dreamvm_resources::DistEvent::SpawnRequest { args, .. } => {
                let ReprView::Cons(head, _) = args.view() else {
                    panic!("spawn args must decode to a cons list, got {args:?}");
                };
                let ReprView::Pid(p) = head.view() else {
                    panic!("first spawn arg must be a pid, got {head:?}");
                };
                assert_eq!(
                    p.inner().creation(),
                    9,
                    "foreign-node pid creation must be preserved (real dist identity)"
                );
            }
            other => panic!("expected DistEvent::SpawnRequest; got {other:?}"),
        }
    }

    /// After a node restart (creation bumped from 1 to 2), pids from the
    /// previous incarnation (creation=1) are rejected while pids from the
    /// new incarnation (creation=2) are accepted.
    ///
    /// This is the core stale-pid invariant the task requires.
    #[test]
    fn collect_rejects_pre_restart_pids_and_accepts_post_restart_pids() {
        use dreamvm_resources::DistInbox;

        let at = atom_table();
        let mut table = process_table(&at);
        let raw = spawn_pid(&mut table);

        let node = raw.node().clone();

        // Pre-restart pid (creation=1) -- stale after the VM restarted with creation=2.
        let pre_restart = ErlPid::new(node.clone(), raw.id(), raw.serial(), 1);
        // Post-restart pid (creation=2) -- the live incarnation.
        let post_restart = ErlPid::new(node.clone(), raw.id(), raw.serial(), 2);

        let local_creation = 2u32;

        // Pre-restart: must be dropped.
        {
            let msg = DistMessage::Send {
                to: pre_restart,
                message: EtfTerm::Integer(99),
                trace_token: None,
            };
            let (tx, rx) = DistInbox::new();
            let pushed = collect_dist_events(&msg, &at, &tx, None, local_creation).unwrap();
            drop(tx);
            assert!(
                !pushed,
                "pre-restart pid (creation=1) must be dropped on a creation=2 VM"
            );
            assert!(rx.drain().is_empty());
        }

        // Post-restart: must be accepted.
        {
            let msg = DistMessage::Send {
                to: post_restart,
                message: EtfTerm::Integer(99),
                trace_token: None,
            };
            let (tx, rx) = DistInbox::new();
            let pushed = collect_dist_events(&msg, &at, &tx, None, local_creation).unwrap();
            drop(tx);
            assert!(
                pushed,
                "post-restart pid (creation=2) must be accepted on a creation=2 VM"
            );
            let events = rx.drain();
            assert_eq!(events.len(), 1);
        }
    }

    // -----------------------------------------------------------------------
    // Q2 bookkeeping stale-detection (dist_links / dist_monitors inserts).
    //
    // The Q2 code in `client.rs` now calls `normalize_inbound_pid` for LINK
    // and MONITOR_P inserts, skipping stale pids.  These tests verify the
    // three canonical creation scenarios that drive that decision.
    //
    // OTP source: `dist.c DOP_LINK` treats a pid with a non-matching creation
    // as external and replies `noproc` rather than inserting into the link
    // table.  `external.c::dec_is_this_node` -- accepts when creation matches
    // `erts_this_node->creation` or when creation == 0 (INTERNAL_LOCAL_SYSNAME
    // sentinel for pre-EPMD / already-stripped terms).
    // -----------------------------------------------------------------------

    /// Q2 bookkeeping: a LINK with a matching creation (live pid) is accepted
    /// by `normalize_inbound_pid` and therefore recorded in dist_links.
    #[test]
    fn q2_link_live_pid_accepted_for_dist_links() {
        let pid = ErlPid::new("dream@host".parse().unwrap(), 7, 0, 4);
        let local_creation = 4u32; // VM incarnation = 4
        let result = normalize_inbound_pid(pid.clone(), local_creation);
        assert!(
            result.is_some(),
            "live pid (creation=4, local=4) must be accepted by Q2 for dist_links insert"
        );
        assert_eq!(
            result.unwrap().creation(),
            0,
            "accepted pid must be stripped to creation=0 for the table key"
        );
    }

    /// Q2 bookkeeping: a LINK with a mismatched non-zero creation (stale pid)
    /// is rejected by `normalize_inbound_pid`; the Q2 code skips the
    /// dist_links insert.
    ///
    /// OTP analogue: `dist.c DOP_LINK` with an external pid (wrong creation)
    /// replies `noproc` and does NOT insert into the link table.
    #[test]
    fn q2_link_stale_pid_rejected_skips_dist_links() {
        let pid = ErlPid::new("dream@host".parse().unwrap(), 7, 0, 3);
        let local_creation = 4u32; // VM incarnation = 4; pid is from incarnation 3
        let result = normalize_inbound_pid(pid, local_creation);
        assert!(
            result.is_none(),
            "stale pid (creation=3, local=4) must be rejected by Q2; dist_links insert skipped"
        );
    }

    /// Q2 bookkeeping: a LINK with creation=0 (pre-EPMD sentinel) is always
    /// accepted by `normalize_inbound_pid`, matching OTP's
    /// `INTERNAL_LOCAL_SYSNAME` sentinel behaviour.
    #[test]
    fn q2_link_creation_zero_always_accepted_for_dist_links() {
        let pid = ErlPid::new("dream@host".parse().unwrap(), 7, 0, 0);
        let local_creation = 4u32;
        let result = normalize_inbound_pid(pid.clone(), local_creation);
        assert!(
            result.is_some(),
            "pid with creation=0 (pre-EPMD sentinel) must always be accepted by Q2"
        );
        assert_eq!(
            result.unwrap().creation(),
            0,
            "already-zero creation must remain 0"
        );
    }

    // -----------------------------------------------------------------------
    // SPAWN_REQUEST with the link option from a REMOTE parent.
    //
    // BEAM-compat regression: both SPAWN_REQUEST adapters used to call
    // `try_spawn_link(remote_parent, ...)`, which requires the parent in the
    // LOCAL table and returned `Ok(None)` for a remote pid -- so a
    // `spawn_link(Node, M, F, A)` from a C BEAM peer never linked, and the two
    // adapters even disagreed on the error (router `badarg` vs sched
    // `system_limit`). The fix routes both through
    // `ProcessTable::apply_dist_spawn_request`.
    //
    // OTP: `erl_process.c::erl_create_process` creates the child + a DIST_PROC
    // link to the remote parent (~13061); the reply sets
    // `ERTS_DIST_SPAWN_FLAG_LINK` (`dist.h:185`, bit 0).
    // -----------------------------------------------------------------------

    /// A SPAWN_REQUEST WITH the link option from a remote parent must spawn the
    /// child, set the reply's link_setup flag (bit 0), and surface the
    /// `(child, remote_parent)` pair in `ApplyOutcome::spawn_links` so the
    /// caller records the dist-side reverse link.
    #[test]
    fn apply_spawn_request_with_link_from_remote_parent_links_and_flags() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

        let at = atom_table();
        let mut table = process_table(&at);

        // A remote requester (different node) -- never in the local table.
        let remote_parent = ErlPid::new("peer@host".parse().unwrap(), 99, 0, 0);
        let req_ref = DreamRef::new(make_erl_ref(7));

        let event = DistEvent::SpawnRequest {
            request_id: req_ref,
            from: DreamPid::new(remote_parent.clone()),
            group_leader: DreamPid::new(remote_parent.clone()),
            module: "erlang".to_owned(),
            function: "apply".to_owned(),
            arity: 0,
            args: off(dreamvm_term::Term::nil()),
            link: true,
            monitor: false,
        };

        let outcome = apply_events_to_table(vec![event], &mut table, &at);

        // Reply: spawned, link_setup bit (bit 0) set, monitor bit clear.
        assert_eq!(outcome.replies.len(), 1, "exactly one SPAWN_REPLY");
        let (child, flags) = match &outcome.replies[0] {
            DistMessage::SpawnReply {
                result: SpawnResult::Spawned(child),
                flags,
                ..
            } => (child.clone(), *flags),
            other => panic!("expected a Spawned SPAWN_REPLY, got {other:?}"),
        };
        assert!(
            flags.link_setup,
            "reply flags bit 0 (ERTS_DIST_SPAWN_FLAG_LINK) must be set"
        );
        assert!(
            !flags.monitor_setup,
            "link-only request: monitor flag bit 1 must be clear"
        );

        // The child carries the remote parent in its local link set.
        let proc = table.get(&child).expect("child must be in the table");
        assert!(
            proc.rare_opt()
                .is_some_and(|r| r.links.contains(&remote_parent)),
            "child's link set must contain the remote parent pid"
        );

        // The dist-side reverse link pair is surfaced for the caller to record
        // in `dist_links` (drives the reverse DOP_EXIT on the child's death).
        assert_eq!(
            outcome.spawn_links,
            vec![(child.clone(), remote_parent.clone())],
            "spawn_links must carry (child, remote_parent) for dist_links insert"
        );
    }

    /// A SPAWN_REQUEST WITH the monitor option from a remote requester must
    /// spawn the child, set the reply's monitor_setup flag (bit 1,
    /// `ERTS_DIST_SPAWN_FLAG_MONITOR`, `dist.h:186`), record the remote
    /// requester in the child's `monitors_in` (keyed on the spawn ref), and
    /// surface the `(spawn_ref, child, remote_watcher)` triple in
    /// `ApplyOutcome::spawn_monitors` so the caller records the dist-side
    /// reverse monitor (driving the reverse DOP_MONITOR_P_EXIT on the child's
    /// death).
    ///
    /// RED-BEFORE-GREEN: before this chunk the `monitor` option was dropped at
    /// collect time, the reply flag was `from_raw(u64::from(link_setup))` (bit
    /// 1 never set), and `spawn_monitors` did not exist.
    ///
    /// OTP: `erl_process.c::erl_create_process` on `SPO_MONITOR` creates an
    /// `ERTS_MON_TYPE_DIST_PROC` monitor keyed on the spawn ref and inserts it
    /// into the child's `ERTS_P_MONITORS` + the connection's monitor table
    /// (~13071-13083); the reply sets `dsflags |= ERTS_DIST_SPAWN_FLAG_MONITOR`
    /// (~13102).
    #[test]
    fn apply_spawn_request_with_monitor_from_remote_parent_monitors_and_flags() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

        let at = atom_table();
        let mut table = process_table(&at);

        let remote_watcher = ErlPid::new("peer@host".parse().unwrap(), 99, 0, 0);
        let req_ref = DreamRef::new(make_erl_ref(11));

        let event = DistEvent::SpawnRequest {
            request_id: req_ref.clone(),
            from: DreamPid::new(remote_watcher.clone()),
            group_leader: DreamPid::new(remote_watcher.clone()),
            module: "erlang".to_owned(),
            function: "apply".to_owned(),
            arity: 0,
            args: off(dreamvm_term::Term::nil()),
            link: false,
            monitor: true,
        };

        let outcome = apply_events_to_table(vec![event], &mut table, &at);

        // Reply: spawned, monitor_setup bit (bit 1) set, link bit clear.
        assert_eq!(outcome.replies.len(), 1, "exactly one SPAWN_REPLY");
        let (child, flags) = match &outcome.replies[0] {
            DistMessage::SpawnReply {
                result: SpawnResult::Spawned(child),
                flags,
                ..
            } => (child.clone(), *flags),
            other => panic!("expected a Spawned SPAWN_REPLY, got {other:?}"),
        };
        assert!(
            flags.monitor_setup,
            "reply flags bit 1 (ERTS_DIST_SPAWN_FLAG_MONITOR) must be set"
        );
        assert!(!flags.link_setup, "monitor-only: link bit must be clear");

        // The child records the remote requester as a watcher keyed on the
        // spawn ref; the child's exit walk over monitors_in emits the DOWN.
        let proc = table.get(&child).expect("child must be in the table");
        assert_eq!(
            proc.rare_opt()
                .and_then(|r| r.monitors_in.get(req_ref.inner())),
            Some(&remote_watcher),
            "child's monitors_in must map the spawn ref to the remote watcher"
        );
        assert!(
            proc.rare_opt().is_none_or(|r| r.links.is_empty()),
            "monitor-only spawn must leave the child's link set empty"
        );

        // The dist-side reverse-monitor triple is surfaced for the caller to
        // record in `dist_monitors` (drives DOP_MONITOR_P_EXIT on child death).
        assert_eq!(
            outcome.spawn_monitors,
            vec![(req_ref.into_inner(), child.clone(), remote_watcher.clone())],
            "spawn_monitors must carry (spawn_ref, child, remote_watcher)"
        );
        assert!(
            outcome.spawn_links.is_empty(),
            "monitor-only spawn must surface no dist_links pair"
        );
    }

    /// A SPAWN_REQUEST carrying BOTH link and monitor sets both reply flag bits
    /// and surfaces both the `spawn_links` pair and the `spawn_monitors` triple.
    /// OTP sets `SPO_LINK | SPO_MONITOR` and replies with both dsflags bits
    /// (`erl_process.c:13099-13103`).
    #[test]
    fn apply_spawn_request_with_link_and_monitor_sets_both_flags() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

        let at = atom_table();
        let mut table = process_table(&at);

        let remote = ErlPid::new("peer@host".parse().unwrap(), 99, 0, 0);
        let req_ref = DreamRef::new(make_erl_ref(12));

        let event = DistEvent::SpawnRequest {
            request_id: req_ref.clone(),
            from: DreamPid::new(remote.clone()),
            group_leader: DreamPid::new(remote.clone()),
            module: "erlang".to_owned(),
            function: "apply".to_owned(),
            arity: 0,
            args: off(dreamvm_term::Term::nil()),
            link: true,
            monitor: true,
        };

        let outcome = apply_events_to_table(vec![event], &mut table, &at);

        let (child, flags) = match &outcome.replies[0] {
            DistMessage::SpawnReply {
                result: SpawnResult::Spawned(child),
                flags,
                ..
            } => (child.clone(), *flags),
            other => panic!("expected a Spawned SPAWN_REPLY, got {other:?}"),
        };
        assert!(
            flags.link_setup && flags.monitor_setup,
            "both reply flag bits (LINK | MONITOR) must be set"
        );

        let proc = table.get(&child).expect("child present");
        assert!(
            proc.rare_opt().is_some_and(|r| r.links.contains(&remote)),
            "child's link set must contain the remote parent"
        );
        assert_eq!(
            proc.rare_opt()
                .and_then(|r| r.monitors_in.get(req_ref.inner())),
            Some(&remote),
            "child's monitors_in must map the spawn ref to the remote watcher"
        );

        assert_eq!(
            outcome.spawn_links,
            vec![(child.clone(), remote.clone())],
            "spawn_links must carry the (child, remote_parent) pair"
        );
        assert_eq!(
            outcome.spawn_monitors,
            vec![(req_ref.into_inner(), child.clone(), remote.clone())],
            "spawn_monitors must carry the (spawn_ref, child, remote_watcher) triple"
        );
    }

    /// A SPAWN_REQUEST WITHOUT the link option spawns the child but leaves the
    /// flag clear and surfaces no `spawn_links` entry.
    #[test]
    fn apply_spawn_request_no_link_from_remote_parent_no_link_no_flag() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

        let at = atom_table();
        let mut table = process_table(&at);
        let remote_parent = ErlPid::new("peer@host".parse().unwrap(), 99, 0, 0);

        let event = DistEvent::SpawnRequest {
            request_id: DreamRef::new(make_erl_ref(8)),
            from: DreamPid::new(remote_parent.clone()),
            group_leader: DreamPid::new(remote_parent.clone()),
            module: "erlang".to_owned(),
            function: "apply".to_owned(),
            arity: 0,
            args: off(dreamvm_term::Term::nil()),
            link: false,
            monitor: false,
        };

        let outcome = apply_events_to_table(vec![event], &mut table, &at);

        let (child, flags) = match &outcome.replies[0] {
            DistMessage::SpawnReply {
                result: SpawnResult::Spawned(child),
                flags,
                ..
            } => (child.clone(), *flags),
            other => panic!("expected a Spawned SPAWN_REPLY, got {other:?}"),
        };
        assert!(
            !flags.link_setup,
            "no-link request: flag bit 0 must be clear"
        );
        assert!(
            !flags.monitor_setup,
            "no-monitor request: flag bit 1 must be clear"
        );
        let proc = table.get(&child).expect("child present");
        assert!(
            proc.rare_opt().is_none_or(|r| r.links.is_empty()),
            "no-link spawn must leave the child's link set empty"
        );
        assert!(
            proc.rare_opt().is_none_or(|r| r.monitors_in.is_empty()),
            "no-monitor spawn must leave the child's monitors_in empty"
        );
        assert!(
            outcome.spawn_links.is_empty(),
            "no-link spawn must surface no dist_links pair"
        );
        assert!(
            outcome.spawn_monitors.is_empty(),
            "no-monitor spawn must surface no dist_monitors triple"
        );
    }

    // -----------------------------------------------------------------------
    // SPAWN_REPLY honours the initiator-side reply mode + custom tags.
    //
    // The cluster-form blocker fix: `dist_spawn_request/4` records the reply
    // tag, `{reply, Mode}` flags, and `{monitor, [{tag, T}]}` DOWN tag in
    // process-owned reply state keyed by the spawn ref; the inbound
    // DOP_SPAWN_REPLY handler consumes it. Without this the reply was always a default-tagged
    // `{spawn_reply, Ref, ok, Pid}` -- so erpc:multicall (which selective-receives
    // only the custom `{T, ReqId, ...}` tag, with `{reply, error_only}` expecting
    // NO success reply) blocked forever. OTP `handle_dist_spawn_reply`
    // (`erl_proc_sig_queue.c:5694`).
    // -----------------------------------------------------------------------

    /// A successful SPAWN_REPLY under `{reply, error_only}` delivers NO success
    /// message (the result arrives via the monitor DOWN instead).
    #[test]
    fn spawn_reply_error_only_suppresses_the_success_message() {
        use dreamvm_process::DistSpawnReplyState;
        use dreamvm_resources::DistEvent;
        use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

        let at = atom_table();
        let mut table = process_table(&at);
        let initiator = spawn_pid(&mut table);
        let spawn_ref = make_erl_ref(21);

        // The BIF would have recorded: error_only -> no_smsg, default tag.
        table.record_dist_spawn_reply_state(
            &initiator,
            spawn_ref.clone(),
            DistSpawnReplyState {
                peer_node: "peer@host".to_owned(),
                reply_tag: off(dreamvm_term::Term::atom_indexed(
                    at.intern("spawn_reply").unwrap(),
                )),
                no_smsg: true,
                no_emsg: false,
                link: false,
                monitor: true,
                monitor_tag: None,
            },
        );

        let child = ErlPid::new("peer@host".parse().unwrap(), 5, 0, 0);
        let event = DistEvent::SpawnReply {
            to: DreamPid::new(initiator.clone()),
            request_id: DreamRef::new(spawn_ref.clone()),
            ok: true,
            pid: DreamPid::new(child),
            error_reason: String::new(),
            link: false,
            monitor: true,
        };

        apply_events_to_table(vec![event], &mut table, &at);

        let proc = table.get(&initiator).expect("initiator present");
        assert_eq!(
            proc.inbox.message_len(),
            0,
            "{{reply, error_only}} on a SUCCESS must deliver no spawn_reply"
        );
        // The state entry is consumed.
        assert!(
            !table.has_dist_spawn_reply_state(&initiator, &spawn_ref),
            "the reply state must be removed once the reply is handled"
        );
    }

    /// A SPAWN_REPLY under `{reply_tag, T}` + `{monitor, [{tag, T}]}` builds the
    /// reply (when sent) with `T`, and records `T` as the custom DOWN tag for the
    /// installed origin monitor. With `error_only` + success, the success message
    /// is suppressed but the monitor + custom DOWN tag are still installed -- the
    /// exact `sr_customtag` shape.
    #[test]
    fn spawn_reply_custom_monitor_tag_is_recorded_for_the_down() {
        use dreamvm_process::DistSpawnReplyState;
        use dreamvm_resources::DistEvent;
        use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

        let at = atom_table();
        let mut table = process_table(&at);
        let initiator = spawn_pid(&mut table);
        let spawn_ref = make_erl_ref(22);
        let mytag = dreamvm_term::Term::atom_indexed(at.intern("mytag").unwrap());

        table.record_dist_spawn_reply_state(
            &initiator,
            spawn_ref.clone(),
            DistSpawnReplyState {
                peer_node: "peer@host".to_owned(),
                reply_tag: off(mytag.clone()),
                no_smsg: true, // error_only
                no_emsg: false,
                link: false,
                monitor: true,
                monitor_tag: Some(off(mytag.clone())),
            },
        );

        let child = ErlPid::new("peer@host".parse().unwrap(), 6, 0, 0);
        let event = DistEvent::SpawnReply {
            to: DreamPid::new(initiator.clone()),
            request_id: DreamRef::new(spawn_ref.clone()),
            ok: true,
            pid: DreamPid::new(child.clone()),
            error_reason: String::new(),
            link: false,
            monitor: true,
        };

        apply_events_to_table(vec![event], &mut table, &at);

        // Success message suppressed by error_only; the origin monitor + custom
        // DOWN tag are installed for the reverse DOP_MONITOR_P_EXIT.
        let proc = table.get(&initiator).expect("initiator present");
        assert_eq!(
            proc.inbox.message_len(),
            0,
            "error_only suppresses the success"
        );
        assert_eq!(
            proc.rare_opt().and_then(|r| r.monitors_out.get(&spawn_ref)),
            Some(&child),
            "the origin monitor must point at the child, keyed by the spawn ref"
        );
        let recorded = table
            .monitor_tags
            .get(&spawn_ref)
            .expect("the custom DOWN tag must be recorded for the spawn ref");
        assert!(
            matches!((recorded.view(), mytag.view()), (ReprView::Atom(a), ReprView::Atom(b)) if a.atom() == b.atom()),
            "the recorded DOWN tag must be `mytag`, got {recorded:?}"
        );
    }

    /// Reply flags confirm only relationships that the requester asked for.
    /// A peer cannot create an initiator-side link or monitor by setting extra
    /// bits on an otherwise valid spawn reply.
    #[test]
    fn spawn_reply_cannot_add_unrequested_link_or_monitor() {
        use dreamvm_process::DistSpawnReplyState;
        use dreamvm_resources::DistEvent;
        use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

        let at = atom_table();
        let mut table = process_table(&at);
        let initiator = spawn_pid(&mut table);
        let spawn_ref = make_erl_ref(28);
        table.record_dist_spawn_reply_state(
            &initiator,
            spawn_ref.clone(),
            DistSpawnReplyState {
                peer_node: "peer@host".to_owned(),
                reply_tag: off(Term::atom_indexed(at.intern("spawn_reply").unwrap())),
                no_smsg: false,
                no_emsg: false,
                link: false,
                monitor: false,
                monitor_tag: None,
            },
        );

        let child = make_erl_pid("peer@host");
        let outcome = apply_events_to_table(
            vec![DistEvent::SpawnReply {
                to: DreamPid::new(initiator.clone()),
                request_id: DreamRef::new(spawn_ref.clone()),
                ok: true,
                pid: DreamPid::new(child.clone()),
                error_reason: String::new(),
                link: true,
                monitor: true,
            }],
            &mut table,
            &at,
        );

        let process = table.get(&initiator).expect("initiator present");
        assert_eq!(process.inbox.message_len(), 1, "the spawn still succeeded");
        assert!(
            process
                .rare_opt()
                .is_none_or(|rare| !rare.links.contains(&child))
        );
        assert!(
            process
                .rare_opt()
                .is_none_or(|rare| !rare.monitors_out.contains_key(&spawn_ref))
        );
        assert!(outcome.spawn_reply_actions.is_empty());
    }

    /// A SPAWN_REPLY with no recorded pending state is stale and is dropped.
    #[test]
    fn spawn_reply_without_state_is_dropped() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

        let at = atom_table();
        let mut table = process_table(&at);
        let initiator = spawn_pid(&mut table);
        let spawn_ref = make_erl_ref(23);
        let child = ErlPid::new("peer@host".parse().unwrap(), 7, 0, 0);

        let event = DistEvent::SpawnReply {
            to: DreamPid::new(initiator.clone()),
            request_id: DreamRef::new(spawn_ref),
            ok: true,
            pid: DreamPid::new(child.clone()),
            error_reason: String::new(),
            link: false,
            monitor: false,
        };

        apply_events_to_table(vec![event], &mut table, &at);

        assert!(
            table
                .get(&initiator)
                .expect("initiator present")
                .inbox
                .message_is_empty(),
            "a reply without pending request state must not reach the process"
        );
    }

    #[test]
    fn collect_spawn_reply_preserves_link_and_monitor_flags() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let at = atom_table();
        let to = make_erl_pid("dream@host");
        let child = make_erl_pid("peer@host");
        let request_id = make_erl_ref(24);
        let message = DistMessage::SpawnReply {
            request_id,
            to,
            flags: SpawnReplyFlags::from_raw(3),
            result: SpawnResult::Spawned(child),
            trace_token: None,
        };
        let (tx, rx) = DistInbox::new();
        assert!(collect_dist_events(&message, &at, &tx, None, 0).unwrap());
        assert!(matches!(
            rx.drain().as_slice(),
            [DistEvent::SpawnReply {
                link: true,
                monitor: true,
                ..
            }]
        ));
    }

    #[test]
    fn requester_exit_monitor_only_reply_queues_remote_demonitor() {
        use dreamvm_process::DistSpawnReplyState;

        let at = atom_table();
        let mut table = process_table(&at);
        let requester = spawn_pid(&mut table);
        let request_ref = make_erl_ref(25);
        let reply_tag = Term::atom_indexed(at.intern("spawn_reply").unwrap());
        table.record_dist_spawn_reply_state(
            &requester,
            request_ref.clone(),
            DistSpawnReplyState {
                peer_node: "peer@host".to_owned(),
                reply_tag: off(reply_tag),
                no_smsg: false,
                no_emsg: false,
                link: false,
                monitor: true,
                monitor_tag: None,
            },
        );
        table.exit_process(
            &requester,
            ExitReason::Abnormal(Term::atom_indexed(at.intern("shutdown").unwrap())),
        );
        assert!(table.has_dist_spawn_cleanup(&requester, &request_ref));

        let child = make_erl_pid("peer@host");
        let outcome = apply_events_to_table(
            vec![DistEvent::SpawnReply {
                to: DreamPid::new(requester.clone()),
                request_id: DreamRef::new(request_ref.clone()),
                ok: true,
                pid: DreamPid::new(child.clone()),
                error_reason: String::new(),
                link: false,
                monitor: true,
            }],
            &mut table,
            &at,
        );
        assert!(!table.has_dist_spawn_cleanup(&requester, &request_ref));
        assert!(table.pending_dist_demonitors.is_empty());
        assert!(matches!(
            outcome.spawn_reply_actions.as_slice(),
            [DistSpawnReplyAction::Demonitor(entry)]
                if entry.target == child && entry.ref_ == request_ref
        ));
    }

    #[test]
    fn abandoned_monitor_only_reply_queues_remote_demonitor() {
        let at = atom_table();
        let mut table = process_table(&at);
        let requester = spawn_pid(&mut table);
        let request_ref = make_erl_ref(27);
        table.record_dist_spawn_cleanup(
            requester.clone(),
            request_ref.clone(),
            dreamvm_process::DistSpawnCleanupState {
                peer_node: "peer@host".to_owned(),
                link: false,
                monitor: true,
                abandoned: true,
                exit_reason: None,
            },
        );
        let child = make_erl_pid("peer@host");
        let outcome = apply_events_to_table(
            vec![DistEvent::SpawnReply {
                to: DreamPid::new(requester.clone()),
                request_id: DreamRef::new(request_ref.clone()),
                ok: true,
                pid: DreamPid::new(child.clone()),
                error_reason: String::new(),
                link: false,
                monitor: true,
            }],
            &mut table,
            &at,
        );
        assert!(table.get(&requester).unwrap().inbox.message_is_empty());
        assert!(table.pending_dist_demonitors.is_empty());
        assert!(matches!(
            outcome.spawn_reply_actions.as_slice(),
            [DistSpawnReplyAction::Demonitor(entry)]
                if entry.target == child && entry.ref_ == request_ref
        ));
    }

    #[test]
    fn spawn_reply_link_before_nodedown_uses_process_owned_backstop() {
        use dreamvm_process::DistSpawnReplyState;

        let at = atom_table();
        let mut table = process_table(&at);
        let requester = spawn_pid(&mut table);
        let request_ref = make_erl_ref(26);
        table.record_dist_spawn_reply_state(
            &requester,
            request_ref.clone(),
            DistSpawnReplyState {
                peer_node: "peer@host".to_owned(),
                reply_tag: off(Term::atom_indexed(at.intern("spawn_reply").unwrap())),
                no_smsg: false,
                no_emsg: false,
                link: true,
                monitor: false,
                monitor_tag: None,
            },
        );
        let child = make_erl_pid("peer@host");
        apply_events_to_table(
            vec![
                DistEvent::SpawnReply {
                    to: DreamPid::new(requester.clone()),
                    request_id: DreamRef::new(request_ref),
                    ok: true,
                    pid: DreamPid::new(child.clone()),
                    error_reason: String::new(),
                    link: true,
                    monitor: false,
                },
                DistEvent::NodeDown {
                    node: "peer@host".to_owned(),
                    cause: DistInboxNodeDownCause::ConnectionClosed,
                    is_hidden: false,
                    notify_node_observers: false,
                    link_pairs: Vec::new(),
                    local_monitors: Vec::new(),
                },
            ],
            &mut table,
            &at,
        );
        let signal = table
            .get_mut(&requester)
            .expect("requester alive")
            .next_signal()
            .expect("nodedown link exit");
        assert!(matches!(
            signal,
            Signal::Exit { from, link_exit: true, .. } if from.inner() == &child
        ));
    }

    /// `MONITOR_P` for a stale pid is forwarded to the apply path (not dropped)
    /// so the apply path can synthesise the correct `noproc` reply.
    ///
    /// Dropping at collect time would leave the remote watcher's `monitor/2`
    /// call hanging indefinitely, which is worse than `noproc`.
    #[test]
    fn collect_monitor_p_stale_pid_is_forwarded_for_noproc() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let at = atom_table();
        let mut table = process_table(&at);
        let raw = spawn_pid(&mut table);

        // Stale pid: creation=1, VM is creation=2.
        let stale_target = ErlPid::new(raw.node().clone(), raw.id(), raw.serial(), 1);
        let watcher = make_erl_pid("watcher@host");
        let ref_ = make_erl_ref(42);

        let msg = DistMessage::MonitorP {
            from: watcher.clone(),
            to: MonitorTarget::Pid(stale_target.clone()),
            ref_: ref_.clone(),
        };

        let (tx, rx) = DistInbox::new();
        let pushed = collect_dist_events(&msg, &at, &tx, None, 2).unwrap(); // local_creation=2
        drop(tx);

        assert!(
            pushed,
            "MONITOR_P with stale pid must be forwarded (not dropped) so apply \
             can synthesise noproc"
        );
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::MonitorP { to, ref_: r, by } => {
                // The stale pid was normalised to creation=0 so the apply path
                // can do the table lookup (which will miss, producing noproc).
                assert_eq!(
                    to.inner().creation(),
                    0,
                    "stale MonitorP target must be normalised to creation=0 for apply lookup"
                );
                assert_eq!(r.inner(), &ref_, "monitor ref preserved");
                assert_eq!(by.inner(), &watcher, "watcher preserved");
            }
            other => panic!("expected DistEvent::MonitorP; got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // ALTACT_SIG_SEND (op 37, OTP 28+) routing -- route_message path
    //
    // OTP 28+ peers advertise DFLAG_ALTACT_SIG and deliver alias-targeted
    // signals and priority messages via DOP_ALTACT_SIG_SEND (op 37) rather
    // than DOP_ALIAS_SEND (op 33).  These tests verify the routing matrix
    // for the route_message shim path (used as the legacy fallback when
    // collect_dist_events returns false).
    //
    // OTP reference: dist.h:182 (DOP_ALTACT_SIG_SEND = 37),
    // dist.h:69 (DFLAG_ALTACT_SIG = 0x20 << 32),
    // dist.c:1646 (encode), dist.c:2579 (decode).
    // -----------------------------------------------------------------------

    /// ALTACT_SIG_SEND with is_exit=false, Pid target delivers the payload to
    /// the target process's mailbox (DOP_SEND semantics).
    ///
    /// OTP 28+ gen_server:call replies arrive via this op when DFLAG_ALTACT_SIG
    /// is negotiated and the reply is targeted at a pid (not an alias).
    #[test]
    fn altact_sig_send_pid_message_delivers_to_mailbox() {
        let at = atom_table();
        let mut table = process_table(&at);
        let target = spawn_pid(&mut table);
        let sender = make_erl_pid("sender@host");

        let msg = Box::new(DistMessage::AltactSigSend {
            from: sender,
            to: AltactTarget::Pid(target.clone()),
            is_exit: false,
            prio: false,
            payload: EtfTerm::Integer(99),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(
            matches!(outcome, RouteOutcome::Delivered { .. }),
            "ALTACT_SIG_SEND pid-message must deliver to the mailbox; got {outcome:?}"
        );
        let proc = table.get(&target).unwrap();
        assert_eq!(proc.inbox.message_len(), 1, "one message in the mailbox");
    }

    /// ALTACT_SIG_SEND with is_exit=false, Pid target, dead process is dropped.
    ///
    /// The dead-pid path mirrors DOP_SEND: silently dropped (no error to sender).
    #[test]
    fn altact_sig_send_pid_message_to_dead_process_is_dropped() {
        let at = atom_table();
        let mut table = process_table(&at);
        let dead_pid = make_erl_pid("ghost@host");

        let msg = Box::new(DistMessage::AltactSigSend {
            from: make_erl_pid("sender@host"),
            to: AltactTarget::Pid(dead_pid),
            is_exit: false,
            prio: false,
            payload: EtfTerm::Integer(1),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(
            matches!(outcome, RouteOutcome::Dropped),
            "ALTACT_SIG_SEND to a dead pid must be dropped; got {outcome:?}"
        );
    }

    /// ALTACT_SIG_SEND with is_exit=false, Name target delivers to a
    /// registered process (DOP_REG_SEND semantics).
    ///
    /// OTP 28+ can deliver priority messages to a registered name via op 37.
    #[test]
    fn altact_sig_send_name_message_delivers_to_registered_process() {
        let at = atom_table();
        let mut table = process_table(&at);
        let target = spawn_pid(&mut table);
        let name_idx = at.intern("myserver").unwrap();
        table
            .register_name(name_idx, target.clone())
            .expect("register should succeed");

        let msg = Box::new(DistMessage::AltactSigSend {
            from: make_erl_pid("sender@host"),
            to: AltactTarget::Name(ErlAtom::from_utf8(b"myserver").unwrap()),
            is_exit: false,
            prio: false,
            payload: EtfTerm::Integer(7),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(
            matches!(outcome, RouteOutcome::Delivered { .. }),
            "ALTACT_SIG_SEND name-message must deliver to the registered process; got {outcome:?}"
        );
        let proc = table.get(&target).unwrap();
        assert_eq!(proc.inbox.message_len(), 1, "one message in the mailbox");
    }

    /// ALTACT_SIG_SEND with is_exit=false, Name target, unknown name is dropped.
    #[test]
    fn altact_sig_send_name_message_unknown_name_dropped() {
        let at = atom_table();
        let mut table = process_table(&at);

        let msg = Box::new(DistMessage::AltactSigSend {
            from: make_erl_pid("sender@host"),
            to: AltactTarget::Name(ErlAtom::from_utf8(b"nobody").unwrap()),
            is_exit: false,
            prio: false,
            payload: EtfTerm::Integer(1),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(
            matches!(outcome, RouteOutcome::Dropped),
            "ALTACT_SIG_SEND to an unknown name must be dropped; got {outcome:?}"
        );
    }

    /// ALTACT_SIG_SEND with is_exit=false, Alias target delivers to the alias
    /// owner (DOP_ALIAS_SEND semantics).
    ///
    /// This is the primary path for OTP 28+ gen_server:call / rpc:call replies:
    /// the reply is addressed to an alias (monitor alias ref) and arrives via
    /// op 37 when DFLAG_ALTACT_SIG is negotiated.
    #[test]
    fn altact_sig_send_alias_message_delivers_to_alias_owner() {
        let at = atom_table();
        let mut table = process_table(&at);
        let owner = spawn_pid(&mut table);
        let alias_ref = make_erl_ref(77);

        // Register the alias in the process table's alias_table.
        table.insert_alias(alias_ref.clone(), owner.clone());

        let msg = Box::new(DistMessage::AltactSigSend {
            from: make_erl_pid("sender@host"),
            to: AltactTarget::Alias(alias_ref),
            is_exit: false,
            prio: false,
            payload: EtfTerm::Integer(42),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(
            matches!(outcome, RouteOutcome::Delivered { .. }),
            "ALTACT_SIG_SEND alias-message must deliver to the alias owner; got {outcome:?}"
        );
        let proc = table.get(&owner).unwrap();
        assert_eq!(proc.inbox.message_len(), 1, "one message in the mailbox");
    }

    /// ALTACT_SIG_SEND with is_exit=false, Alias target, absent alias is dropped.
    ///
    /// Mirrors DOP_ALIAS_SEND: a deregistered alias is silently dropped.
    /// OTP: `erts_proc_sig_send_alias_msg` -- absent alias = no-op.
    #[test]
    fn altact_sig_send_alias_message_absent_alias_dropped() {
        let at = atom_table();
        let mut table = process_table(&at);
        let alias_ref = make_erl_ref(999);
        // No alias registered.

        let msg = Box::new(DistMessage::AltactSigSend {
            from: make_erl_pid("sender@host"),
            to: AltactTarget::Alias(alias_ref),
            is_exit: false,
            prio: false,
            payload: EtfTerm::Integer(1),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(
            matches!(outcome, RouteOutcome::Dropped),
            "ALTACT_SIG_SEND to an absent alias must be dropped; got {outcome:?}"
        );
    }

    /// ALTACT_SIG_SEND with is_exit=true, Pid target pushes an exit signal
    /// with EXIT2 semantics (direct exit/2, not link-propagated).
    ///
    /// OTP: dist.c:2628 -- `erts_proc_sig_send_dist_exit` (not linked).
    #[test]
    fn altact_sig_send_pid_exit_pushes_signal_not_link_propagated() {
        let at = atom_table();
        let mut table = process_table(&at);
        let target = spawn_pid(&mut table);
        let sender = make_erl_pid("sender@host");

        let msg = Box::new(DistMessage::AltactSigSend {
            from: sender,
            to: AltactTarget::Pid(target.clone()),
            is_exit: true,
            prio: false,
            payload: EtfTerm::Atom(ErlAtom::from_utf8(b"shutdown").unwrap()),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(
            matches!(outcome, RouteOutcome::SignalPushed { .. }),
            "ALTACT_SIG_SEND exit-to-pid must push an exit signal; got {outcome:?}"
        );
        let proc = table.get_mut(&target).unwrap();
        assert_eq!(proc.inbox.signal_len(), 1, "one signal queued");
        match proc.inbox.next_signal().unwrap() {
            Signal::Exit { link_exit, .. } => {
                assert!(
                    !link_exit,
                    "ALTACT_SIG exit must NOT be link-propagated (EXIT2 semantics)"
                );
            }
            other => panic!("expected Signal::Exit; got {other:?}"),
        }
    }

    /// ALTACT_SIG_SEND with is_exit=true, Alias target resolves the alias ref
    /// to its owning pid and delivers a (non-link-propagated) exit signal.
    ///
    /// OTP passes the alias ref straight to `erts_proc_sig_send_dist_exit`,
    /// which resolves it to the owning process at delivery time
    /// (`dist.c:2649-2683`). A BEAM process that handed out an alias and
    /// expects a remote peer to `exit(Alias, Reason)` must see the exit.
    #[test]
    fn altact_sig_send_alias_exit_delivers_to_owner() {
        let at = atom_table();
        let mut table = process_table(&at);
        let owner = spawn_pid(&mut table);
        let alias_ref = make_erl_ref(55);
        table.insert_alias(alias_ref.clone(), owner.clone());

        let msg = Box::new(DistMessage::AltactSigSend {
            from: make_erl_pid("sender@host"),
            to: AltactTarget::Alias(alias_ref),
            is_exit: true,
            prio: false,
            payload: EtfTerm::Atom(ErlAtom::from_utf8(b"kill").unwrap()),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(
            matches!(outcome, RouteOutcome::SignalPushed { .. }),
            "ALTACT_SIG_SEND alias-targeted exit must push an exit to the owner; \
             got {outcome:?}"
        );
        let proc = table.get_mut(&owner).unwrap();
        assert_eq!(
            proc.inbox.signal_len(),
            1,
            "one exit signal queued for owner"
        );
        match proc.inbox.next_signal().unwrap() {
            Signal::Exit { link_exit, .. } => {
                assert!(
                    !link_exit,
                    "ALTACT_SIG alias exit must NOT be link-propagated (EXIT2 semantics)"
                );
            }
            other => panic!("expected Signal::Exit; got {other:?}"),
        }
    }

    /// ALTACT_SIG_SEND alias-targeted exit to a deregistered/unknown alias ref
    /// is a no-op (OTP drops it; the owner is gone or the alias was cleared).
    #[test]
    fn altact_sig_send_alias_exit_unknown_alias_is_dropped() {
        let at = atom_table();
        let mut table = process_table(&at);
        let unknown_alias = make_erl_ref(77);

        let msg = Box::new(DistMessage::AltactSigSend {
            from: make_erl_pid("sender@host"),
            to: AltactTarget::Alias(unknown_alias),
            is_exit: true,
            prio: false,
            payload: EtfTerm::Atom(ErlAtom::from_utf8(b"kill").unwrap()),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(
            matches!(outcome, RouteOutcome::Dropped),
            "exit to an unknown alias ref must be dropped; got {outcome:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Exit-reason depth + size cap
    //
    // OTP wire spec: dist.c case DOP_EXIT (line 2747).
    // DREAM extension: depth/size caps guard against OOM from a misbehaving
    // peer; the exit signal is still delivered with a sanitised reason atom.
    // -----------------------------------------------------------------------

    /// A normal-sized exit reason (a plain atom) is preserved unmodified.
    ///
    /// Verifies that the cap check does not interfere with legitimate reasons.
    #[test]
    fn exit_reason_normal_size_preserved() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let from = make_erl_pid("peer@host");

        // A simple atom reason: "shutdown".  Well within depth and size limits.
        let msg = Box::new(DistMessage::Exit {
            from: from.clone(),
            to: pid.clone(),
            reason: EtfTerm::Atom(ErlAtom::from_utf8(b"shutdown").unwrap()),
            trace_token: None,
        });

        route_message(msg, &mut table, &at);

        let proc = table.get_mut(&pid).unwrap();
        let sig = proc.next_signal().unwrap();
        match sig {
            Signal::Exit {
                reason: ExitReason::Abnormal(t),
                ..
            } => {
                // Must be the interned `shutdown` atom, not the substitution.
                let ReprView::Atom(idx) = t.view() else {
                    panic!("expected Atom repr for shutdown reason; got {t:?}");
                };
                let name = idx.atom().as_str();
                assert_eq!(
                    name, "shutdown",
                    "normal-size reason must pass through unchanged"
                );
            }
            other => panic!("expected Signal::Exit with Abnormal reason; got {other:?}"),
        }
    }

    /// An exit reason that exceeds `MAX_EXIT_REASON_SIZE_BYTES` is replaced by
    /// the atom `oversized_exit_reason`.
    ///
    /// The exit signal is still delivered (signal semantics preserved); only
    /// the reason term is sanitised.
    #[test]
    fn exit_reason_oversized_binary_substituted() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let from = make_erl_pid("hostile@peer");

        // A binary blob well over MAX_EXIT_REASON_SIZE_BYTES (4096).
        let big_bytes = vec![0xFFu8; MAX_EXIT_REASON_SIZE_BYTES + 1];
        let msg = Box::new(DistMessage::Exit {
            from: from.clone(),
            to: pid.clone(),
            reason: EtfTerm::Binary(big_bytes),
            trace_token: None,
        });

        route_message(msg, &mut table, &at);

        let proc = table.get_mut(&pid).unwrap();
        let sig = proc.next_signal().unwrap();
        match sig {
            Signal::Exit {
                reason: ExitReason::Abnormal(t),
                ..
            } => {
                let ReprView::Atom(idx) = t.view() else {
                    panic!("expected Atom repr for substituted reason; got {t:?}");
                };
                let name = idx.atom().as_str();
                assert_eq!(
                    name, "oversized_exit_reason",
                    "oversized binary reason must be replaced by oversized_exit_reason atom"
                );
            }
            other => panic!("expected Signal::Exit with Abnormal reason; got {other:?}"),
        }
    }

    /// An exit reason with nesting depth exceeding `MAX_EXIT_REASON_DEPTH` is
    /// replaced by the atom `oversized_exit_reason`.
    ///
    /// Constructs a chain of single-element tuples deep enough to exceed the
    /// cap and verifies the substitution fires via EXIT2 (DOP_EXIT2 path).
    #[test]
    fn exit_reason_deep_tuple_substituted() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let from = make_erl_pid("hostile@peer");

        // Build a term nested MAX_EXIT_REASON_DEPTH + 2 levels deep.
        let mut deep: EtfTerm = EtfTerm::Atom(ErlAtom::from_utf8(b"leaf").unwrap());
        for _ in 0..(MAX_EXIT_REASON_DEPTH + 2) {
            deep = EtfTerm::Tuple(vec![deep]);
        }

        let msg = Box::new(DistMessage::Exit2 {
            from: from.clone(),
            to: pid.clone(),
            reason: deep,
            trace_token: None,
        });

        route_message(msg, &mut table, &at);

        let proc = table.get_mut(&pid).unwrap();
        let sig = proc.next_signal().unwrap();
        match sig {
            Signal::Exit {
                reason: ExitReason::Abnormal(t),
                ..
            } => {
                let ReprView::Atom(idx) = t.view() else {
                    panic!("expected Atom repr for substituted reason; got {t:?}");
                };
                let name = idx.atom().as_str();
                assert_eq!(
                    name, "oversized_exit_reason",
                    "deeply-nested reason must be replaced by oversized_exit_reason atom"
                );
            }
            other => panic!("expected Signal::Exit with Abnormal reason; got {other:?}"),
        }
    }

    /// `etf_term_depth_and_size` correctly measures a flat atom term.
    #[test]
    fn depth_and_size_atom() {
        let t = EtfTerm::Atom(ErlAtom::from_utf8(b"hello").unwrap());
        let (depth, size) = etf_term_depth_and_size(&t);
        assert_eq!(depth, 1, "atom has depth 1");
        assert_eq!(size, 5, "atom 'hello' has 5 bytes");
    }

    /// `etf_term_depth_and_size` tracks nesting depth through a tuple chain.
    #[test]
    fn depth_and_size_nested_tuple() {
        // {{{ok}}} -- 4 levels of tuple, innermost is atom `ok` (2 bytes).
        let inner = EtfTerm::Atom(ErlAtom::from_utf8(b"ok").unwrap());
        let mid = EtfTerm::Tuple(vec![inner]);
        let outer = EtfTerm::Tuple(vec![EtfTerm::Tuple(vec![mid])]);
        let (depth, size) = etf_term_depth_and_size(&outer);
        assert_eq!(depth, 4, "{{{{ok}}}} must have depth 4");
        assert_eq!(size, 2, "size is the leaf atom 'ok' (2 bytes)");
    }
}
