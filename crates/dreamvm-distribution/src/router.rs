//! Incoming distribution control-message router.
//!
//! Translates decoded `erly_erldist::DistMessage` variants into DREAM process
//! operations: mailbox delivery, signal queue insertions, and monitor table
//! updates.  This is the seam between the dist protocol and the process model.
//!
//! # Design
//!
//! The receive path has one boundary: decoded wire messages are classified
//! against the receiving inbox's exact VM identity domain and become retained
//! [`DistEvent`] values. The scheduler later applies those events to its local
//! resident state. No second router rewrites visible node or creation fields.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_atom_table::AtomTableError;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::SeqTraceToken;
use dreamvm_process::{
    DistSpawnOutcome, DistSpawnReplyAction, DistSpawnReplyInput, DistSpawnReplyResult, ExitReason,
    MonitorNodesOpts, MonitorObject, OutgoingMonitorTarget, PendingDistRelationshipNoproc,
    ProcessTable, RegName, signal_queue::Signal,
};
use dreamvm_resources::{
    DistEvent, DistInboxNodeDownCause, DistInboxSender, DistMonitorObject, DistMonitorRecipient,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::{
    OwnedMessageEnvelope, SelectedEtfExitEnvelope, SelectedEtfExitReason, SelectedEtfSeqTraceToken,
    SelectedMessageFrom, StagedToken,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{OffHeapTerm, ReprView, Term};
use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[inline]
fn transfer_term(term: Term) -> OffHeapTerm {
    OffHeapTerm::detach(&term)
}
use erly_erldist::{AltactTarget, SpawnOptList, SpawnOption, SpawnReplyFlags, SpawnResult};
use erly_erldist_tokio::{DistMessage, MonitorTarget};
use erly_symbols::{NodeName, Pid as ErlPid, Ref as ErlRef};

use crate::error::DistError;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::term_conv::etf_to_dream_in_domain;

/// Enforce the OTP control opcodes whose source pid must belong to the
/// distribution entry that carried the frame.
///
/// This is deliberately role-sensitive. Message senders, group leaders,
/// spawn parents/group leaders, monitor-exit objects, and alternative-action
/// senders are semantic identities and are not connection-bound by OTP.
pub(crate) fn validate_peer_bound_control_source(
    msg: &DistMessage,
    peer_node: &erly_symbols::NodeName,
) -> Result<(), DistError> {
    let (opcode, source) = match msg {
        DistMessage::Link { from, .. } => ("LINK", from),
        DistMessage::UnlinkId { from, .. } => ("UNLINK_ID", from),
        DistMessage::UnlinkIdAck { from, .. } => ("UNLINK_ID_ACK", from),
        DistMessage::MonitorP { from, .. } => ("MONITOR_P", from),
        DistMessage::DemonitorP { from, .. } => ("DEMONITOR_P", from),
        DistMessage::Exit { from, .. } => ("EXIT", from),
        DistMessage::PayloadExit { from, .. } => ("PAYLOAD_EXIT", from),
        DistMessage::Exit2 { from, .. } => ("EXIT2", from),
        DistMessage::PayloadExit2 { from, .. } => ("PAYLOAD_EXIT2", from),
        _ => return Ok(()),
    };
    if source.node().as_str() == peer_node.as_str() {
        return Ok(());
    }
    Err(DistError::PeerSourceMismatch {
        opcode,
        expected: peer_node.clone(),
        actual: source.node().as_str().to_owned(),
    })
}

fn classify_local_pid(
    pid: ErlPid,
    domain: &dreamvm_term::VmIdentityDomain,
) -> Result<Option<DreamPid>, DistError> {
    let classified = domain.classify_pid(pid, None)?;
    Ok(classified
        .local_parts(domain)
        .is_some()
        .then_some(classified))
}

fn admitted_local_ref(
    reference: ErlRef,
    domain: &dreamvm_term::VmIdentityDomain,
) -> Result<DreamRef, DistError> {
    let display = reference.to_string();
    let classified = domain.classify_ref(reference, None)?;
    if classified.local_parts(domain).is_none() {
        return Err(DistError::NonLocalControlIdentity {
            kind: "reference",
            value: display,
        });
    }
    Ok(classified)
}

fn admitted_external_pid(
    pid: ErlPid,
    domain: &dreamvm_term::VmIdentityDomain,
    kind: &'static str,
) -> Result<DreamPid, DistError> {
    let display = pid.to_string();
    let classified = domain.classify_pid(pid, None)?;
    if classified.local_parts(domain).is_some() {
        return Err(DistError::UnexpectedLocalControlIdentity {
            kind,
            value: display,
        });
    }
    Ok(classified)
}

fn admitted_external_ref(
    reference: ErlRef,
    domain: &dreamvm_term::VmIdentityDomain,
    kind: &'static str,
) -> Result<DreamRef, DistError> {
    let display = reference.to_string();
    let classified = domain.classify_ref(reference, None)?;
    if classified.local_parts(domain).is_some() {
        return Err(DistError::UnexpectedLocalControlIdentity {
            kind,
            value: display,
        });
    }
    Ok(classified)
}

/// Decode a peer payload directly into the receiving VM's identity domain.
///
/// Exact-current pids, ports, and refs become Internal identities. Foreign or
/// stale-incarnation identities remain External. This domain-aware decode is
/// the single payload choke point; no visible-field rewrite may manufacture
/// local authority.
/// Re-materialise the wire `Opts` list of a `DOP_SPAWN_REQUEST` as an ETF term.
///
/// `erly-erldist` decodes the list into a `SpawnOptList`, naming the handful
/// of forms it models and keeping everything else in `SpawnOption::Other` as
/// the original term, so this reverses exactly what its encoder would emit. The
/// receiver validates the reconstructed list against OTP's closed accepted set;
/// it must therefore see the elements this crate does not model, not just the
/// named ones.
///
/// # Errors
///
/// `SpawnOption` is `#[non_exhaustive]`, so a future `erly-erldist` can name a
/// form this function has no rendering for. That is a version skew, not peer
/// input, and it returns [`DistError::UnsupportedTermShape`] rather than
/// guessing an encoding -- an option rendered wrong would be validated against
/// the wrong grammar and could spawn a process the peer did not ask for.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn spawn_opts_to_etf(options: &SpawnOptList) -> Result<erly_etf::Term, DistError> {
    use erly_etf::Term as EtfTerm;
    // An improper (or non-list) `Opts` is not a framing fault: OTP's
    // `erts_parse_spawn_opts` returns 1 for it, `dist.c` folds that into
    // `am_badopt` like every other non-zero return, and the connection lives.
    // `SpawnOptList` deliberately withholds the elements decoded before the
    // tail -- OTP discards its own parse at that point -- so hand the tail
    // through as the options term. `parse_dist_spawn_opts` rejects anything
    // that is not `Nil` or `Cons`, which reaches the same `badopt` verdict by
    // the same authority instead of a second grammar here.
    let options = match options.options() {
        Ok(options) => options,
        Err(tail) => return Ok(tail.clone()),
    };
    fn atom(name: &[u8]) -> EtfTerm {
        EtfTerm::Atom(erly_symbols::Atom::from_utf8(name).expect("static option atom"))
    }
    /// Mirror `erly-erldist`'s own `encode_u64_as_term` width selection so a
    /// value round-trips to the same ETF shape it arrived in.
    fn encode_u64_etf(v: u64) -> EtfTerm {
        if v <= u64::from(u8::MAX) {
            EtfTerm::SmallInteger(v as u8)
        } else if v <= i32::MAX as u64 {
            EtfTerm::Integer(v as i32)
        } else {
            let mut digits = Vec::with_capacity(8);
            let mut remaining = v;
            while remaining > 0 {
                digits.push((remaining & 0xff) as u8);
                remaining >>= 8;
            }
            EtfTerm::BigInt(erly_etf::BigInt {
                sign: erly_etf::Sign::Positive,
                digits,
            })
        }
    }
    let elements: Vec<EtfTerm> = options
        .iter()
        .map(|opt| match opt {
            SpawnOption::Link => Ok(atom(b"link")),
            SpawnOption::Monitor => Ok(atom(b"monitor")),
            SpawnOption::Priority(p) => Ok(EtfTerm::Tuple(vec![
                atom(b"priority"),
                EtfTerm::Atom(p.clone()),
            ])),
            SpawnOption::MaxHeapSize(n) => Ok(EtfTerm::Tuple(vec![
                atom(b"max_heap_size"),
                encode_u64_etf(*n),
            ])),
            SpawnOption::Other(t) => Ok(t.clone()),
            _ => Err(DistError::UnsupportedTermShape {
                reason: "spawn request option variant not modelled by this erly-erldist",
            }),
        })
        .collect::<Result<Vec<EtfTerm>, DistError>>()?;
    if elements.is_empty() {
        Ok(EtfTerm::Nil)
    } else {
        Ok(EtfTerm::List {
            elements,
            tail: Box::new(EtfTerm::Nil),
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn parse_selected_dist_spawn_options(
    options: &SpawnOptList,
) -> Result<dreamvm_resources::SelectedInboundDistSpawnOptions, ()> {
    use dreamvm_resources::{
        SelectedInboundDistSpawnOptions as Selected, SelectedInboundDistSpawnPriority as Priority,
    };
    use erly_etf::Term;

    fn atom_is(term: &Term, name: &str) -> bool {
        matches!(term, Term::Atom(atom) if atom.as_str() == name)
    }

    fn bool_value(term: &Term) -> Result<bool, ()> {
        if atom_is(term, "true") {
            Ok(true)
        } else if atom_is(term, "false") {
            Ok(false)
        } else {
            Err(())
        }
    }

    fn proper_elements(term: &Term) -> Result<&[Term], ()> {
        match term {
            Term::Nil => Ok(&[]),
            Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => Ok(elements),
            _ => Err(()),
        }
    }

    fn validate_link_options(term: &Term) -> Result<(), ()> {
        proper_elements(term)?.iter().try_for_each(|option| {
            if atom_is(option, "priority") {
                Ok(())
            } else {
                Err(())
            }
        })
    }

    fn validate_monitor_options(term: &Term) -> Result<(), ()> {
        proper_elements(term)?.iter().try_for_each(|option| {
            if atom_is(option, "priority") {
                return Ok(());
            }
            let Term::Tuple(fields) = option else {
                return Err(());
            };
            let [key, value] = fields.as_slice() else {
                return Err(());
            };
            if atom_is(key, "tag") {
                return Ok(());
            }
            if atom_is(key, "alias")
                && ["explicit_unalias", "demonitor", "reply_demonitor"]
                    .iter()
                    .any(|name| atom_is(value, name))
            {
                return Ok(());
            }
            Err(())
        })
    }

    fn usize_value(term: &Term) -> Result<usize, ()> {
        erly_etf::term_to_u64(term)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or(())
    }

    fn set_max_heap_size(term: &Term, selected: &mut Selected) -> Result<(), ()> {
        match term {
            Term::Map(entries) => {
                let mut saw_size = false;
                for (key, value) in entries {
                    if atom_is(key, "size") {
                        let size = usize_value(value)?;
                        selected.max_heap_size = (size != 0).then_some(size);
                        saw_size = true;
                    } else if atom_is(key, "kill") {
                        selected.max_heap_size_kill = Some(bool_value(value)?);
                    } else if atom_is(key, "error_logger") {
                        selected.max_heap_size_error_logger = Some(bool_value(value)?);
                    } else if atom_is(key, "include_shared_binaries") {
                        let _ = bool_value(value)?;
                    }
                }
                saw_size.then_some(()).ok_or(())
            }
            _ => {
                let size = usize_value(term)?;
                selected.max_heap_size = (size != 0).then_some(size);
                Ok(())
            }
        }
    }

    let elements = options.options().map_err(|_| ())?;
    let mut selected = Selected::default();
    for option in elements {
        match option {
            SpawnOption::Link => selected.link = true,
            SpawnOption::Monitor => selected.monitor = true,
            SpawnOption::Priority(priority) => {
                selected.priority = Some(match priority.as_str() {
                    "max" => Priority::Max,
                    "high" => Priority::High,
                    "normal" => Priority::Normal,
                    "low" => Priority::Low,
                    _ => return Err(()),
                });
            }
            SpawnOption::MaxHeapSize(size) => {
                let size = usize::try_from(*size).map_err(|_| ())?;
                selected.max_heap_size = (size != 0).then_some(size);
            }
            SpawnOption::Other(Term::Tuple(fields)) => {
                let [key, value] = fields.as_slice() else {
                    return Err(());
                };
                let Term::Atom(key) = key else {
                    return Err(());
                };
                match key.as_str() {
                    "priority" => {
                        let Term::Atom(priority) = value else {
                            return Err(());
                        };
                        selected.priority = Some(match priority.as_str() {
                            "max" => Priority::Max,
                            "high" => Priority::High,
                            "normal" => Priority::Normal,
                            "low" => Priority::Low,
                            _ => return Err(()),
                        });
                    }
                    "async_dist" => selected.async_dist = Some(bool_value(value)?),
                    "message_queue_data" => {
                        selected.message_queue_data_off_heap =
                            Some(if atom_is(value, "off_heap") {
                                true
                            } else if atom_is(value, "on_heap") {
                                false
                            } else {
                                return Err(());
                            });
                    }
                    "min_heap_size" => selected.min_heap_size = Some(usize_value(value)?),
                    "max_heap_size" => set_max_heap_size(value, &mut selected)?,
                    "min_bin_vheap_size" => {
                        selected.min_bin_vheap_size = Some(usize_value(value)?);
                    }
                    "fullsweep_after" => {
                        selected.fullsweep_after = Some(
                            u32::try_from(erly_etf::term_to_u64(value).ok_or(())?)
                                .map_err(|_| ())?,
                        );
                    }
                    "scheduler" => selected.scheduler = Some(usize_value(value)?),
                    "link" => {
                        validate_link_options(value)?;
                        selected.link = true;
                    }
                    "monitor" => {
                        validate_monitor_options(value)?;
                        selected.monitor = true;
                    }
                    _ => return Err(()),
                }
            }
            SpawnOption::Other(_) => return Err(()),
            _ => return Err(()),
        }
    }
    Ok(selected)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn decode_inbound_payload(
    payload: &erly_etf::Term,
    atom_table: &Arc<AtomTable>,
    domain: &dreamvm_term::VmIdentityDomain,
) -> Result<Option<Term>, DistError> {
    etf_to_dream_checked(payload, atom_table, domain)
}

#[cfg(feature = "term-heap-kernel-migration")]
const SELECTED_INBOUND_MAX_TERMS: usize = 65_536;
#[cfg(feature = "term-heap-kernel-migration")]
const SELECTED_INBOUND_MAX_SCALAR_BYTES: usize = 32 * 1024 * 1024;

#[cfg(feature = "term-heap-kernel-migration")]
fn compile_selected_etf_recipe(
    source: &erly_etf::Term,
    atom_table: &Arc<AtomTable>,
    domain: &dreamvm_term::VmIdentityDomain,
) -> Result<Option<dreamvm_etf::SelectedEtfTermBuildRecipe>, DistError> {
    use dreamvm_atom_table::AtomTableError;
    use dreamvm_etf::{
        SelectedEtfTermBuildLimits, SelectedEtfTermBuildRecipe, SelectedEtfTermBuildRecipeFailure,
    };

    let recipe = match SelectedEtfTermBuildRecipe::from_structurally_validated(
        source,
        domain,
        SelectedEtfTermBuildLimits::new(
            SELECTED_INBOUND_MAX_TERMS,
            SELECTED_INBOUND_MAX_SCALAR_BYTES,
        ),
    ) {
        Ok(recipe) => recipe,
        Err(SelectedEtfTermBuildRecipeFailure::Capacity)
        | Err(SelectedEtfTermBuildRecipeFailure::LocalIdentity(_)) => return Ok(None),
        Err(SelectedEtfTermBuildRecipeFailure::Identity(error)) => return Err(error.into()),
    };
    let admission = recipe.try_for_each_atom(|atom| atom_table.intern(atom.as_str()).map(|_| ()));
    match admission {
        Ok(()) => Ok(Some(recipe)),
        Err(AtomTableError::CapExceeded { .. })
        | Err(AtomTableError::ProcessCapacityExceeded { .. }) => {
            Err(DistError::AtomCapExceeded { cap: 0 })
        }
        Err(_) => Ok(None),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn etf_i64(term: &erly_etf::Term) -> Option<i64> {
    match term {
        erly_etf::Term::SmallInteger(value) => Some(i64::from(*value)),
        erly_etf::Term::Integer(value) => Some(i64::from(*value)),
        erly_etf::Term::BigInt(value) => {
            let mut magnitude = 0_u64;
            for digit in value.digits.iter().rev().copied() {
                magnitude = magnitude.checked_mul(256)?.checked_add(u64::from(digit))?;
            }
            match value.sign {
                erly_etf::Sign::Positive => i64::try_from(magnitude).ok(),
                erly_etf::Sign::Negative if magnitude == (1_u64 << 63) => Some(i64::MIN),
                erly_etf::Sign::Negative => i64::try_from(magnitude).ok()?.checked_neg(),
            }
        }
        _ => None,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn decode_selected_trace_token(
    token: Option<&erly_etf::Term>,
    atom_table: &Arc<AtomTable>,
    domain: &dreamvm_term::VmIdentityDomain,
) -> Result<Option<SelectedEtfSeqTraceToken>, DistError> {
    let Some(erly_etf::Term::Tuple(fields)) = token else {
        return Ok(None);
    };
    if fields.len() != 5 {
        return Ok(None);
    }
    let Some(label) = compile_selected_etf_recipe(&fields[1], atom_table, domain)? else {
        return Ok(None);
    };
    let sender = match &fields[3] {
        erly_etf::Term::Pid(pid) => {
            match atom_table.intern(pid.node().as_str()) {
                Ok(_) => {}
                Err(AtomTableError::CapExceeded { .. })
                | Err(AtomTableError::ProcessCapacityExceeded { .. }) => {
                    return Err(DistError::AtomCapExceeded { cap: 0 });
                }
                Err(_) => return Ok(None),
            }
            Some(domain.classify_pid(pid.clone(), None)?)
        }
        _ => None,
    };
    let (Some(flags), Some(serial_curr), Some(serial_prev)) = (
        etf_i64(&fields[0]),
        etf_i64(&fields[2]),
        etf_i64(&fields[4]),
    ) else {
        return Ok(None);
    };
    let timestamp = flags & 0x38;
    Ok(Some(SelectedEtfSeqTraceToken::new(
        Arc::new(label),
        serial_prev,
        serial_curr,
        flags & 0x01 != 0,
        flags & 0x02 != 0,
        flags & 0x04 != 0,
        timestamp == 0x08,
        timestamp == 0x20,
        timestamp == 0x10,
        sender,
    )))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn compile_selected_exit_reason(
    reason: &erly_etf::Term,
    atom_table: &Arc<AtomTable>,
    domain: &dreamvm_term::VmIdentityDomain,
) -> Result<SelectedEtfExitReason, DistError> {
    if let erly_etf::Term::Atom(atom) = reason {
        match atom.as_str() {
            "normal" => return Ok(SelectedEtfExitReason::Normal),
            "kill" => return Ok(SelectedEtfExitReason::Kill),
            _ => {}
        }
    }
    if let Some(recipe) = compile_selected_etf_recipe(reason, atom_table, domain)? {
        return Ok(SelectedEtfExitReason::abnormal(recipe));
    }

    let malformed = erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(erly_symbols::Atom::known("error")),
        erly_etf::Term::Atom(erly_symbols::Atom::known("malformed_reason")),
    ]);
    let Some(recipe) = compile_selected_etf_recipe(&malformed, atom_table, domain)? else {
        unreachable!("the bounded canonical malformed-reason recipe must compile")
    };
    Ok(SelectedEtfExitReason::abnormal(recipe))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn compile_selected_exit_envelope(
    reason: &erly_etf::Term,
    trace_token: Option<&erly_etf::Term>,
    atom_table: &Arc<AtomTable>,
    domain: &dreamvm_term::VmIdentityDomain,
) -> Result<SelectedEtfExitEnvelope, DistError> {
    let trace_token = decode_selected_trace_token(trace_token, atom_table, domain)?;
    let reason = compile_selected_exit_reason(reason, atom_table, domain)?;
    Ok(SelectedEtfExitEnvelope::new(reason, trace_token))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn compile_selected_message(
    payload: &erly_etf::Term,
    trace_token: Option<&erly_etf::Term>,
    atom_table: &Arc<AtomTable>,
    domain: &dreamvm_term::VmIdentityDomain,
    priority: bool,
    peer_node: &NodeName,
) -> Result<Option<OwnedMessageEnvelope>, DistError> {
    let token = decode_selected_trace_token(trace_token, atom_table, domain)?
        .map_or(StagedToken::Reset, StagedToken::InstallEtf);
    let Some(payload) = compile_selected_etf_recipe(payload, atom_table, domain)? else {
        return Ok(None);
    };
    Ok(Some(OwnedMessageEnvelope::from_etf_recipe(
        payload,
        token,
        priority,
        SelectedMessageFrom::Atom(peer_node.as_atom().clone()),
    )))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn decode_optional_trace_token(
    token: Option<&erly_etf::Term>,
    atom_table: &Arc<AtomTable>,
    domain: &dreamvm_term::VmIdentityDomain,
) -> Result<Option<Term>, DistError> {
    token
        .map(|term| etf_to_dream_in_domain(term, atom_table, domain))
        .transpose()
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn decode_exit_reason(
    reason: &erly_etf::Term,
    atom_table: &Arc<AtomTable>,
    domain: &dreamvm_term::VmIdentityDomain,
) -> Result<Term, DistError> {
    match etf_to_dream_in_domain(reason, atom_table, domain) {
        Ok(reason) => Ok(reason),
        Err(error @ DistError::AtomCapExceeded { .. })
        | Err(error @ DistError::IdentityClassification(_)) => Err(error),
        Err(_) => Ok(malformed_exit_reason_dream_term(atom_table)),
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
// collect_dist_events: push DistEvents without touching resident state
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn etf_to_dream_checked(
    etf: &erly_etf::Term,
    atom_table: &Arc<AtomTable>,
    domain: &dreamvm_term::VmIdentityDomain,
) -> Result<Option<dreamvm_term::Term>, DistError> {
    match etf_to_dream_in_domain(etf, atom_table, domain) {
        Ok(term) => Ok(Some(term)),
        Err(DistError::AtomCapExceeded { .. }) => Err(DistError::AtomCapExceeded { cap: 0 }),
        Err(error @ DistError::IdentityClassification(_)) => Err(error),
        Err(_) => Ok(None), // benign error: unsupported shape, etc.
    }
}

/// Push one decoded distribution message onto a [`DistInboxSender`] as a
/// [`DistEvent`], without touching resident state.
///
/// All ETF-to-DREAM term conversion and identity classification happen here; the
/// scheduler receives ready-to-apply values via the inbox and performs all
/// resident mutations itself at slot entry.
///
/// # Stale-pid detection
///
/// For each locally-destined pid field (`to` on
/// SEND/EXIT/LINK/UNLINK/MONITOR_P/MONITOR_P_EXIT), the receiving inbox's
/// identity domain classifies the exact wire value:
///
/// - exact-current values retain VM-local provenance;
/// - stale or foreign values remain external. Most event types
///   are silently dropped (mirrors OTP's silent drop for a send to an old
///   pid: the process does not exist in this incarnation).  `MONITOR_P` with
///   a stale pid is forwarded to the apply path, which synthesises the
///   correct `noproc` reply; dropping it here would leave the remote
///   watcher's `monitor/2` hanging.
///
/// # Connection-level recording
///
/// Per the design, the dist side STILL records `dist_links` / `dist_monitors`
/// on the `PeerConnection` before pushing the `DistEvent` (the "option (a)"
/// resolution). Only resident writes move to the scheduler. Callers
/// that need connection-level recording (i.e. `PeerConnection::route_events`)
/// perform that recording before calling this function.
///
/// # Noproc MONITOR_P
///
/// `collect_dist_events` pushes `DistEvent::MonitorP` without checking pid
/// liveness (no resident authority exists here), even for stale pids (see
/// above). The standalone [`apply_events_to_table`] reference path handles the
/// noproc case directly. Production `Scheduler::apply_dist_events` queues the
/// reply in owner state for the daemon to flush on its next loop iteration.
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
///    dropped here, matching OTP's `DOP_REG_SEND` behaviour.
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
/// # Errors
///
/// Returns [`DistError::AtomCapExceeded`] when the atom table is full and the
/// peer tried to intern a new atom via an inbound frame. Any other conversion
/// error (unsupported shape, decode failure) is mapped to `Ok(false)` so
/// routing of subsequent messages in the batch is not aborted.
pub fn collect_dist_events(
    msg: &DistMessage,
    atom_table: &Arc<AtomTable>,
    inbox: &DistInboxSender,
    peer_node: &erly_symbols::NodeName,
) -> Result<bool, DistError> {
    collect_dist_events_for_recipient(msg, atom_table, inbox, peer_node, None)
}

/// Collect one wire message while preserving a connection-classified monitor
/// recipient.
///
/// `monitor_route` is consulted only for `MONITOR_P_EXIT`. `PeerConnection`
/// supplies the canonical local reference and its process-or-channel recipient,
/// then retires that entry only after this function successfully pushes the
/// event. Standalone router callers leave it `None` and retain ordinary process
/// delivery.
///
/// # Errors
///
/// Returns `DistError::PeerSourceMismatch` if `msg` is one of the
/// connection-bound opcodes (LINK, UNLINK_ID, UNLINK_ID_ACK, MONITOR_P,
/// DEMONITOR_P, EXIT, PAYLOAD_EXIT, EXIT2, PAYLOAD_EXIT2) and its source pid
/// names a node other than `peer_node`. Returns `DistError::AtomCapExceeded`
/// when the local atom table is full and this message would intern a new
/// atom (a name pre-filter avoids this for most message shapes, but not
/// every decode path). Returns `DistError::IdentityClassification` if a wire
/// pid or reference embedded in the message is malformed. Returns
/// `DistError::NonLocalControlIdentity` if a control field OTP requires to
/// resolve locally (e.g. an alias ref) classifies as foreign. Returns
/// `DistError::UnsupportedTermShape` if the message payload contains a term
/// shape DREAM cannot represent. Any other conversion failure (a stale pid,
/// an unregistered name, a benign decode mismatch) is mapped to `Ok(false)`
/// rather than an error, so routing of subsequent messages in the caller's
/// batch is not aborted.
///
/// # Panics
///
/// Never in practice: the three `expect("exit sender classified above")`
/// calls in the `AltactSigSend` exit arms (`is_exit = true`) read back
/// `exit_from`, which is computed unconditionally at the top of the
/// `AltactSigSend` handler whenever `is_exit` is true, with `?` already
/// returning early on a classification failure. By the time an `is_exit =
/// true` match arm runs, `exit_from` is therefore always `Some`.
pub fn collect_dist_events_for_recipient(
    msg: &DistMessage,
    atom_table: &Arc<AtomTable>,
    inbox: &DistInboxSender,
    peer_node: &erly_symbols::NodeName,
    monitor_route: Option<(DreamRef, DistMonitorRecipient)>,
) -> Result<bool, DistError> {
    validate_peer_bound_control_source(msg, peer_node)?;
    let identity_domain = inbox.identity_domain();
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
            let Some(normalized_to) = classify_local_pid(to.clone(), identity_domain)? else {
                return Ok(false); // stale pid: drop silently
            };
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                let Some(message) = compile_selected_message(
                    message,
                    trace_token.as_ref(),
                    atom_table,
                    identity_domain,
                    false,
                    peer_node,
                )?
                else {
                    return Ok(false);
                };
                inbox.push(DistEvent::Send {
                    to: normalized_to,
                    message,
                });
                Ok(true)
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let token_term =
                    decode_optional_trace_token(trace_token.as_ref(), atom_table, identity_domain)?;
                match decode_inbound_payload(message, atom_table, identity_domain)? {
                    Some(dream_msg) => {
                        inbox.push(DistEvent::Send {
                            to: normalized_to,
                            msg: transfer_term(dream_msg),
                            trace_token: token_term.map(transfer_term),
                        });
                        Ok(true)
                    }
                    None => Ok(false),
                }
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
            let Some(normalized_to) = classify_local_pid(to.clone(), identity_domain)? else {
                return Ok(false); // stale pid: drop silently
            };
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                let Some(message) = compile_selected_message(
                    message,
                    trace_token.as_ref(),
                    atom_table,
                    identity_domain,
                    false,
                    peer_node,
                )?
                else {
                    return Ok(false);
                };
                inbox.push(DistEvent::Send {
                    to: normalized_to,
                    message,
                });
                Ok(true)
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let token_term =
                    decode_optional_trace_token(trace_token.as_ref(), atom_table, identity_domain)?;
                match decode_inbound_payload(message, atom_table, identity_domain)? {
                    Some(dream_msg) => {
                        inbox.push(DistEvent::Send {
                            to: normalized_to,
                            msg: transfer_term(dream_msg),
                            trace_token: token_term.map(transfer_term),
                        });
                        Ok(true)
                    }
                    None => Ok(false),
                }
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
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                match compile_selected_message(
                    message,
                    trace_token.as_ref(),
                    atom_table,
                    identity_domain,
                    false,
                    peer_node,
                ) {
                    Ok(Some(message)) => {
                        inbox.push(DistEvent::RegSend {
                            to_name: to_name.as_str().to_owned(),
                            message,
                        });
                        Ok(true)
                    }
                    Ok(None) => Ok(false),
                    Err(error) => Err(error),
                }
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let token_term =
                    decode_optional_trace_token(trace_token.as_ref(), atom_table, identity_domain)?;
                match decode_inbound_payload(message, atom_table, identity_domain) {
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
                        if matches!(
                            e,
                            DistError::AtomCapExceeded { .. }
                                | DistError::IdentityClassification(_)
                        ) {
                            return Err(e);
                        }
                        Ok(false)
                    }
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
            let Some(normalized_to) = classify_local_pid(to.clone(), identity_domain)? else {
                return Ok(false); // stale pid: drop silently
            };
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                let envelope = compile_selected_exit_envelope(
                    reason,
                    trace_token.as_ref(),
                    atom_table,
                    identity_domain,
                )?;
                inbox.push(DistEvent::Exit {
                    to: normalized_to,
                    from: DreamPid::external(from.clone()),
                    envelope,
                    link_exit: true,
                });
                Ok(true)
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let reason_term = decode_exit_reason(reason, atom_table, identity_domain)?;
                // Convert the raw ETF token to a DREAM Term. A decode failure
                // is silently dropped (the exit signal is delivered without a
                // token), matching OTP's resilience policy for dist messages.
                let token_term =
                    decode_optional_trace_token(trace_token.as_ref(), atom_table, identity_domain)?;
                inbox.push(DistEvent::Exit {
                    to: normalized_to,
                    from: DreamPid::external(from.clone()),
                    reason: transfer_term(reason_term),
                    link_exit: true,
                    trace_token: token_term.map(transfer_term),
                });
                Ok(true)
            }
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
            let Some(normalized_to) = classify_local_pid(to.clone(), identity_domain)? else {
                return Ok(false); // stale pid: drop silently
            };
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                let envelope = compile_selected_exit_envelope(
                    reason,
                    trace_token.as_ref(),
                    atom_table,
                    identity_domain,
                )?;
                inbox.push(DistEvent::Exit {
                    to: normalized_to,
                    from: DreamPid::external(from.clone()),
                    envelope,
                    link_exit: false,
                });
                Ok(true)
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let reason_term = decode_exit_reason(reason, atom_table, identity_domain)?;
                let token_term =
                    decode_optional_trace_token(trace_token.as_ref(), atom_table, identity_domain)?;
                inbox.push(DistEvent::Exit {
                    to: normalized_to,
                    from: DreamPid::external(from.clone()),
                    reason: transfer_term(reason_term),
                    link_exit: false,
                    trace_token: token_term.map(transfer_term),
                });
                Ok(true)
            }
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
            let Some(normalized_to) = classify_local_pid(to.clone(), identity_domain)? else {
                return Ok(false); // stale pid: drop silently
            };
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                let envelope = compile_selected_exit_envelope(
                    reason,
                    trace_token.as_ref(),
                    atom_table,
                    identity_domain,
                )?;
                inbox.push(DistEvent::Exit {
                    to: normalized_to,
                    from: DreamPid::external(from.clone()),
                    envelope,
                    link_exit: true,
                });
                Ok(true)
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let reason_term = decode_exit_reason(reason, atom_table, identity_domain)?;
                let token_term =
                    decode_optional_trace_token(trace_token.as_ref(), atom_table, identity_domain)?;
                inbox.push(DistEvent::Exit {
                    to: normalized_to,
                    from: DreamPid::external(from.clone()),
                    reason: transfer_term(reason_term),
                    link_exit: true,
                    trace_token: token_term.map(transfer_term),
                });
                Ok(true)
            }
        }

        DistMessage::PayloadExit2 {
            from,
            to,
            reason,
            trace_token,
        } => {
            let Some(normalized_to) = classify_local_pid(to.clone(), identity_domain)? else {
                return Ok(false); // stale pid: drop silently
            };
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                let envelope = compile_selected_exit_envelope(
                    reason,
                    trace_token.as_ref(),
                    atom_table,
                    identity_domain,
                )?;
                inbox.push(DistEvent::Exit {
                    to: normalized_to,
                    from: DreamPid::external(from.clone()),
                    envelope,
                    link_exit: false,
                });
                Ok(true)
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let reason_term = decode_exit_reason(reason, atom_table, identity_domain)?;
                let token_term =
                    decode_optional_trace_token(trace_token.as_ref(), atom_table, identity_domain)?;
                inbox.push(DistEvent::Exit {
                    to: normalized_to,
                    from: DreamPid::external(from.clone()),
                    reason: transfer_term(reason_term),
                    link_exit: false,
                    trace_token: token_term.map(transfer_term),
                });
                Ok(true)
            }
        }

        // -------------------------------------------------------------------
        // LINK -- remote process establishes a link to a local one.
        // -------------------------------------------------------------------
        DistMessage::Link { from, to } => {
            // OTP replies with EXIT noproc when the pid names this node but
            // an old incarnation. Retain that stale target as External so
            // the apply path cannot address a recycled resident process and
            // can queue the reply on the connection that carried this LINK.
            let normalized_to = identity_domain.classify_pid(to.clone(), None)?;
            if normalized_to.local_parts(identity_domain).is_none()
                && identity_domain.wire_identity().atom() != to.node()
            {
                return Err(DistError::NonLocalControlIdentity {
                    kind: "link target pid",
                    value: to.to_string(),
                });
            }
            inbox.push(DistEvent::Link {
                to: normalized_to,
                from: DreamPid::external(from.clone()),
            });
            Ok(true)
        }

        // -------------------------------------------------------------------
        // MONITOR_P (pid target) -- remote process monitors a local one.
        // Name-targeted monitors are forwarded as MonitorPName for the
        // scheduler to resolve because collection has no resident authority.
        // -------------------------------------------------------------------
        DistMessage::MonitorP { from, to, ref_ } => match to {
            MonitorTarget::Pid(target_pid) => {
                // A stale pid for this node must still receive the required
                // `noproc` reply, but it remains External so it cannot address a
                // recycled current process. A pid for another node is malformed
                // on this connection and fails closed.
                let admitted_to = identity_domain.classify_pid(target_pid.clone(), None)?;
                if admitted_to.local_parts(identity_domain).is_none()
                    && identity_domain.wire_identity().atom() != target_pid.node()
                {
                    return Err(DistError::NonLocalControlIdentity {
                        kind: "monitor target pid",
                        value: target_pid.to_string(),
                    });
                }
                inbox.push(DistEvent::MonitorP {
                    peer_node: peer_node.clone(),
                    to: admitted_to,
                    ref_: DreamRef::external(ref_.clone()),
                    by: DreamPid::external(from.clone()),
                });
                Ok(true)
            }
            MonitorTarget::Name(name) => {
                // The collect path has no resident authority; pass the name
                // through as MonitorPName for the scheduler's drain.
                //
                // OTP: dist.c:2375-2378 -- `erts_whereis_name_to_id`
                // resolves the atom; if undefined or a port, the noproc
                // reply is sent immediately.
                inbox.push(DistEvent::MonitorPName {
                    peer_node: peer_node.clone(),
                    name: name.as_str().to_owned(),
                    ref_: DreamRef::external(ref_.clone()),
                    by: DreamPid::external(from.clone()),
                });
                Ok(true)
            }
        },

        // -------------------------------------------------------------------
        // DEMONITOR_P (pid target) -- remote process removes a monitor.
        // -------------------------------------------------------------------
        DistMessage::DemonitorP { to, ref_, .. } => match to {
            MonitorTarget::Pid(watched) => {
                let Some(normalized_to) = classify_local_pid(watched.clone(), identity_domain)?
                else {
                    // A stale demonitor for this node is a no-op. Crucially, do
                    // not let it bind a recycled current process.
                    if identity_domain.wire_identity().atom() == watched.node() {
                        return Ok(false);
                    }
                    return Err(DistError::NonLocalControlIdentity {
                        kind: "demonitor target pid",
                        value: watched.to_string(),
                    });
                };
                inbox.push(DistEvent::DemonitorP {
                    to: normalized_to,
                    // The peer minted this ref when it established MONITOR_P.
                    // Preserve that external provenance: visible equality with
                    // one of this VM's refs must never confer local authority.
                    ref_: DreamRef::external(ref_.clone()),
                });
                Ok(true)
            }
            MonitorTarget::Name(name) => {
                // The collect path has no resident authority; pass the name
                // through as DemonitorPName for the scheduler's drain to
                // resolve and remove.
                //
                // OTP: dist.c:2440-2456 -- `is_atom(watched)` looks up the
                // name-keyed monitor by ref and deletes it.
                inbox.push(DistEvent::DemonitorPName {
                    peer_node: peer_node.clone(),
                    name: name.as_str().to_owned(),
                    // As above, this is the remote initiator's ref, not a
                    // locally minted ref bounced back by the peer.
                    ref_: DreamRef::external(ref_.clone()),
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
                MonitorTarget::Pid(p) => DistMonitorObject::Pid(admitted_external_pid(
                    p.clone(),
                    identity_domain,
                    "MONITOR_P_EXIT watched pid",
                )?),
                MonitorTarget::Name(name) => DistMonitorObject::Name(name.as_str().to_owned()),
            };
            let Some(normalized_to) = classify_local_pid(to.clone(), identity_domain)? else {
                return Ok(false); // stale pid: watcher is on a previous incarnation, drop
            };
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                let recipient = match monitor_route.as_ref() {
                    Some((_, recipient)) => recipient.clone(),
                    None => DistMonitorRecipient::Process(normalized_to),
                };
                let admitted_ref = match monitor_route.as_ref() {
                    Some((retained_ref, _)) => retained_ref.clone(),
                    None => admitted_local_ref(ref_.clone(), identity_domain)?,
                };
                let reason = compile_selected_exit_reason(reason, atom_table, identity_domain)?;
                inbox.push(DistEvent::MonitorPExit {
                    recipient,
                    ref_: admitted_ref,
                    from,
                    reason,
                });
                Ok(true)
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                match decode_inbound_payload(reason, atom_table, identity_domain) {
                    Ok(Some(reason_term)) => {
                        let recipient = match monitor_route.as_ref() {
                            Some((_, recipient)) => recipient.clone(),
                            None => DistMonitorRecipient::Process(normalized_to),
                        };
                        let admitted_ref = match monitor_route.as_ref() {
                            Some((retained_ref, _)) => retained_ref.clone(),
                            None => admitted_local_ref(ref_.clone(), identity_domain)?,
                        };
                        inbox.push(DistEvent::MonitorPExit {
                            recipient,
                            // The connection table retained the original local
                            // capability; otherwise the exact echoed wire ref was
                            // classified once against the receiving domain.
                            ref_: admitted_ref,
                            from,
                            reason: transfer_term(reason_term),
                        });
                        Ok(true)
                    }
                    Ok(None) => Ok(false),
                    Err(e) => {
                        if matches!(
                            e,
                            DistError::AtomCapExceeded { .. }
                                | DistError::IdentityClassification(_)
                        ) {
                            return Err(e);
                        }
                        Ok(false)
                    }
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
                MonitorTarget::Pid(p) => DistMonitorObject::Pid(admitted_external_pid(
                    p.clone(),
                    identity_domain,
                    "PAYLOAD_MONITOR_P_EXIT watched pid",
                )?),
                MonitorTarget::Name(name) => DistMonitorObject::Name(name.as_str().to_owned()),
            };
            let Some(normalized_to) = classify_local_pid(to.clone(), identity_domain)? else {
                return Ok(false); // stale pid: watcher is on a previous incarnation, drop
            };
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                let recipient = match monitor_route.as_ref() {
                    Some((_, recipient)) => recipient.clone(),
                    None => DistMonitorRecipient::Process(normalized_to),
                };
                let admitted_ref = match monitor_route.as_ref() {
                    Some((retained_ref, _)) => retained_ref.clone(),
                    None => admitted_local_ref(ref_.clone(), identity_domain)?,
                };
                let reason = compile_selected_exit_reason(reason, atom_table, identity_domain)?;
                inbox.push(DistEvent::MonitorPExit {
                    recipient,
                    ref_: admitted_ref,
                    from,
                    reason,
                });
                Ok(true)
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                match decode_inbound_payload(reason, atom_table, identity_domain) {
                    Ok(Some(reason_term)) => {
                        let recipient = match monitor_route.as_ref() {
                            Some((_, recipient)) => recipient.clone(),
                            None => DistMonitorRecipient::Process(normalized_to),
                        };
                        let admitted_ref = match monitor_route.as_ref() {
                            Some((retained_ref, _)) => retained_ref.clone(),
                            None => admitted_local_ref(ref_.clone(), identity_domain)?,
                        };
                        inbox.push(DistEvent::MonitorPExit {
                            recipient,
                            // Retained/classified exactly as in the legacy payload
                            // variant above.
                            ref_: admitted_ref,
                            from,
                            reason: transfer_term(reason_term),
                        });
                        Ok(true)
                    }
                    Ok(None) => Ok(false),
                    Err(e) => {
                        if matches!(
                            e,
                            DistError::AtomCapExceeded { .. }
                                | DistError::IdentityClassification(_)
                        ) {
                            return Err(e);
                        }
                        Ok(false)
                    }
                }
            }
        }

        // -------------------------------------------------------------------
        // UNLINK_ID -- OTP-23 unlink protocol.
        // -------------------------------------------------------------------
        DistMessage::UnlinkId { id, from, to } => {
            let Some(normalized_to) = classify_local_pid(to.clone(), identity_domain)? else {
                return Ok(false); // stale pid: drop silently
            };
            inbox.push(DistEvent::Unlink {
                to: normalized_to,
                from: DreamPid::external(from.clone()),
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
            let Some(normalized_to) = classify_local_pid(to.clone(), identity_domain)? else {
                return Ok(false); // stale pid: drop silently
            };
            inbox.push(DistEvent::UnlinkAck {
                to: normalized_to,
                from: DreamPid::external(from.clone()),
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
            let Some(normalized_to) = classify_local_pid(to.clone(), identity_domain)? else {
                return Ok(false); // stale pid: drop silently
            };
            inbox.push(DistEvent::SetGroupLeader {
                to: normalized_to,
                // The leader field is a semantic pid, not a declaration that
                // the identity belongs to the sending peer. OTP forwards a
                // process's group leader verbatim, so a remote request can
                // legitimately point back into this receiving VM.
                leader: identity_domain.classify_pid(from.clone(), None)?,
            });
            Ok(true)
        }

        // -------------------------------------------------------------------
        // ALIAS_SEND (op 33 / 33+TT op 34) -- send to a process alias.
        //
        // OTP 24+ alias delivery: the sender ships a message to an alias
        // `ErlRef` (created by `erlang:alias/1` or `monitor/3` with the
        // `{alias,...}` option). The resident owner's alias registry maps the
        // ref to the owning pid. If the alias has been deregistered the message
        // is silently dropped at apply time.
        //
        // OTP citation: `dist.c:2555-2576` (receive handler).
        // -------------------------------------------------------------------
        DistMessage::AliasSend {
            alias,
            message,
            trace_token,
            ..
        } => {
            // op 34 (`DOP_ALIAS_SEND_TT`) carries `token = tuple[4]`; op 33
            // carries none and OTP substitutes `NIL`. Decode before the payload
            // so a malformed token surfaces the same way a malformed payload
            // does.
            let alias = admitted_local_ref(alias.clone(), identity_domain)?;
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                match compile_selected_message(
                    message,
                    trace_token.as_ref(),
                    atom_table,
                    identity_domain,
                    false,
                    peer_node,
                ) {
                    Ok(Some(message)) => {
                        inbox.push(DistEvent::AliasSend { alias, message });
                        Ok(true)
                    }
                    Ok(None) => Ok(false),
                    Err(error) => Err(error),
                }
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let token_term =
                    decode_optional_trace_token(trace_token.as_ref(), atom_table, identity_domain)?;
                match decode_inbound_payload(message, atom_table, identity_domain) {
                    Ok(Some(dream_msg)) => {
                        inbox.push(DistEvent::AliasSend {
                            alias,
                            msg: transfer_term(dream_msg),
                            priority: false,
                            trace_token: token_term.map(transfer_term),
                        });
                        Ok(true)
                    }
                    Ok(None) => Ok(false),
                    Err(e) => {
                        if matches!(
                            e,
                            DistError::AtomCapExceeded { .. }
                                | DistError::IdentityClassification(_)
                        ) {
                            return Err(e);
                        }
                        Ok(false)
                    }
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
            let request_id = admitted_external_ref(
                request_id.clone(),
                identity_domain,
                "SPAWN_REQUEST request id",
            )?;
            let from =
                admitted_external_pid(from.clone(), identity_domain, "SPAWN_REQUEST parent pid")?;
            let group_leader = identity_domain.classify_pid(group_leader.clone(), None)?;
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                use dreamvm_resources::{
                    SelectedInboundDistSpawnRejection, SelectedInboundDistSpawnRequest,
                };

                let system_limit = || {
                    SelectedInboundDistSpawnRequest::Reject(
                        SelectedInboundDistSpawnRejection::SystemLimit,
                    )
                };
                let request = if !options.is_proper() {
                    SelectedInboundDistSpawnRequest::Reject(
                        SelectedInboundDistSpawnRejection::BadOpt,
                    )
                } else {
                    let module_admitted = atom_table.intern(module.as_str()).is_ok();
                    let function_admitted = atom_table.intern(function.as_str()).is_ok();
                    if !module_admitted || !function_admitted {
                        system_limit()
                    } else {
                        let options = match parse_selected_dist_spawn_options(options) {
                            Ok(options) => options,
                            Err(()) => {
                                inbox.push(DistEvent::SpawnRequest {
                                    peer_node: peer_node.clone(),
                                    request_id,
                                    from,
                                    group_leader,
                                    request: SelectedInboundDistSpawnRequest::Reject(
                                        SelectedInboundDistSpawnRejection::BadOpt,
                                    ),
                                });
                                return Ok(true);
                            }
                        };
                        let arguments_are_exact = match arg_list {
                            erly_etf::Term::Nil => *arity == 0,
                            erly_etf::Term::List { elements, tail } => {
                                matches!(tail.as_ref(), erly_etf::Term::Nil)
                                    && usize::try_from(*arity).ok() == Some(elements.len())
                            }
                            _ => false,
                        };
                        if !arguments_are_exact {
                            return Err(DistError::UnsupportedTermShape {
                                reason: "SPAWN_REQUEST argument list does not match MFA arity",
                            });
                        }
                        let arguments = match compile_selected_etf_recipe(
                            arg_list,
                            atom_table,
                            identity_domain,
                        ) {
                            Ok(Some(arguments)) => Some(arguments),
                            Ok(None) | Err(DistError::AtomCapExceeded { .. }) => None,
                            Err(error) => return Err(error),
                        };
                        match arguments {
                            Some(arguments) => SelectedInboundDistSpawnRequest::Build {
                                module: module.clone(),
                                function: function.clone(),
                                arity: *arity,
                                arguments: Arc::new(arguments),
                                options,
                            },
                            None => system_limit(),
                        }
                    }
                };
                inbox.push(DistEvent::SpawnRequest {
                    peer_node: peer_node.clone(),
                    request_id,
                    from,
                    group_leader,
                    request,
                });
                Ok(true)
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                // Decode the ETF arg list under the inbox's VM identity domain.
                // Exact-current identities become provenance-bearing local
                // wrappers; stale and foreign identities remain external.
                // The `Opts` list travels whole: the receiver validates a closed
                // set and answers `badopt` for anything outside it, which it cannot
                // decide from link/monitor booleans. Re-materialise the ETF list
                // the peer sent (`SpawnOption::Other` already holds unrecognised
                // elements verbatim) and decode it under the same identity domain
                // as the arguments -- a `{monitor, [{tag, Pid}]}` tag can carry an
                // identity, and it must be classified, not trusted.
                // A variant this build cannot render is dropped like any other
                // undecodable payload in this arm (`Ok(None)` below takes the same
                // exit): silently answering `badopt` would tell the peer its option
                // list was wrong when the truth is that this node is behind.
                let Ok(opts_etf) = spawn_opts_to_etf(options) else {
                    return Ok(false);
                };
                let opts_term = match decode_inbound_payload(&opts_etf, atom_table, identity_domain)
                {
                    Ok(Some(term)) => term,
                    Ok(None) => return Ok(false),
                    Err(e) => {
                        if matches!(
                            e,
                            DistError::AtomCapExceeded { .. }
                                | DistError::IdentityClassification(_)
                        ) {
                            return Err(e);
                        }
                        return Ok(false);
                    }
                };
                match decode_inbound_payload(arg_list, atom_table, identity_domain) {
                    Ok(Some(args_term)) => {
                        inbox.push(DistEvent::SpawnRequest {
                            peer_node: peer_node.clone(),
                            request_id,
                            from,
                            // Like DOP_GROUP_LEADER's leader field, the spawn
                            // group leader is forwarded verbatim by the sender and
                            // may identify a process in the receiving VM.
                            group_leader,
                            module: module.as_str().to_owned(),
                            function: function.as_str().to_owned(),
                            arity: *arity,
                            args: transfer_term(args_term),
                            options: transfer_term(opts_term),
                        });
                        Ok(true)
                    }
                    Ok(None) => Ok(false),
                    Err(e) => {
                        if matches!(
                            e,
                            DistError::AtomCapExceeded { .. }
                                | DistError::IdentityClassification(_)
                        ) {
                            return Err(e);
                        }
                        Ok(false)
                    }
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
            let Some(normalized_to) = classify_local_pid(to.clone(), identity_domain)? else {
                return Ok(false); // stale pid: drop silently
            };
            let link = flags.link_setup;
            let monitor = flags.monitor_setup;
            match result {
                SpawnResult::Spawned(pid) => {
                    let pid = admitted_external_pid(
                        pid.clone(),
                        identity_domain,
                        "SPAWN_REPLY child pid",
                    )?;
                    inbox.push(DistEvent::SpawnReply {
                        to: normalized_to,
                        request_id: admitted_local_ref(request_id.clone(), identity_domain)?,
                        ok: true,
                        pid,
                        error_reason: String::new(),
                        link,
                        monitor,
                    });
                    Ok(true)
                }
                SpawnResult::Error(reason_atom) => {
                    // Use a zero pid as the error-case pid (not meaningful).
                    inbox.push(DistEvent::SpawnReply {
                        to: normalized_to.clone(),
                        request_id: admitted_local_ref(request_id.clone(), identity_domain)?,
                        ok: false,
                        pid: normalized_to,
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
        //   is_exit=true,  Alias  -> DistEvent::AliasExit (resolve the alias
        //                            in the scheduler's apply path).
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
            // OTP accepts any pid in this semantic field and its decoder
            // internalizes an exact-current identity. Exit delivery retains
            // the sender (including in a trapped {'EXIT', From, Reason}), so
            // preserving local authority here is observable.
            let exit_from = (*is_exit)
                .then(|| identity_domain.classify_pid(from.clone(), None))
                .transpose()?;
            match (is_exit, to) {
                // ---- message signals (is_exit = false) --------------------
                (false, AltactTarget::Pid(pid)) => {
                    let Some(normalized_to) = classify_local_pid(pid.clone(), identity_domain)?
                    else {
                        return Ok(false); // stale pid: drop silently
                    };
                    // AltactSigSend carries a token in `trace_token` when
                    // `ERTS_DOP_ALTACT_SIG_FLG_TOKEN` (0x02) is set. Decode it
                    // and forward in `DistEvent::Send::trace_token`.
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        let Some(message) = compile_selected_message(
                            payload,
                            altact_trace_token.as_ref(),
                            atom_table,
                            identity_domain,
                            *prio,
                            peer_node,
                        )?
                        else {
                            return Ok(false);
                        };
                        inbox.push(DistEvent::Send {
                            to: normalized_to,
                            message,
                        });
                        Ok(true)
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    {
                        let token_term = decode_optional_trace_token(
                            altact_trace_token.as_ref(),
                            atom_table,
                            identity_domain,
                        )?;
                        match decode_inbound_payload(payload, atom_table, identity_domain)? {
                            Some(dream_msg) => {
                                inbox.push(DistEvent::Send {
                                    to: normalized_to,
                                    msg: transfer_term(dream_msg),
                                    trace_token: token_term.map(transfer_term),
                                });
                                Ok(true)
                            }
                            None => Ok(false),
                        }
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
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        let Some(message) = compile_selected_message(
                            payload,
                            altact_trace_token.as_ref(),
                            atom_table,
                            identity_domain,
                            *prio,
                            peer_node,
                        )?
                        else {
                            return Ok(false);
                        };
                        inbox.push(DistEvent::RegSend {
                            to_name: name.as_str().to_owned(),
                            message,
                        });
                        Ok(true)
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    {
                        let token_term = decode_optional_trace_token(
                            altact_trace_token.as_ref(),
                            atom_table,
                            identity_domain,
                        )?;
                        match decode_inbound_payload(payload, atom_table, identity_domain)? {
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
                }
                (false, AltactTarget::Alias(alias)) => {
                    // Alias-targeted message: same as DOP_ALIAS_SEND, but the
                    // op-37 wire form can carry the EEP-76 priority flag
                    // (`ERTS_DOP_ALTACT_SIG_FLG_PRIO`). Forward it; the apply site
                    // only honours it when the resolved alias is itself an active
                    // priority alias (OTP's receiver-side `prio &
                    // ERTS_ML_FLG_PRIO_ALIAS` gate).
                    //
                    // The TOKEN flag applies to the alias target exactly as it
                    // does to the pid and name targets: OTP reads `token` once
                    // for the whole opcode and passes it to
                    // `erts_proc_sig_send_dist_altact_msg`.
                    let alias = admitted_local_ref(alias.clone(), identity_domain)?;
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        let Some(message) = compile_selected_message(
                            payload,
                            altact_trace_token.as_ref(),
                            atom_table,
                            identity_domain,
                            *prio,
                            peer_node,
                        )?
                        else {
                            return Ok(false);
                        };
                        inbox.push(DistEvent::AliasSend { alias, message });
                        Ok(true)
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    {
                        let token_term = decode_optional_trace_token(
                            altact_trace_token.as_ref(),
                            atom_table,
                            identity_domain,
                        )?;
                        match decode_inbound_payload(payload, atom_table, identity_domain)? {
                            Some(dream_msg) => {
                                inbox.push(DistEvent::AliasSend {
                                    alias,
                                    msg: transfer_term(dream_msg),
                                    priority: *prio,
                                    trace_token: token_term.map(transfer_term),
                                });
                                Ok(true)
                            }
                            None => Ok(false),
                        }
                    }
                }

                // ---- exit signals (is_exit = true) ------------------------
                // EXIT semantics: ALTACT_SIG_SEND exit is a direct exit/2
                // signal (not link-propagated), matching EXIT2 semantics.
                // OTP: dist.c:2628 -- `erts_proc_sig_send_dist_exit`.
                (true, AltactTarget::Pid(pid)) => {
                    let Some(normalized_to) = classify_local_pid(pid.clone(), identity_domain)?
                    else {
                        return Ok(false); // stale pid: drop silently
                    };
                    // OTP passes the op-37 token through to
                    // `erts_proc_sig_send_dist_exit` for every target form
                    // (`dist.c` `case DOP_ALTACT_SIG_SEND`), so a pid-targeted
                    // exit installs it exactly like `DOP_EXIT2_TT` does.
                    #[cfg(feature = "term-heap-kernel-migration")]
                    let envelope = compile_selected_exit_envelope(
                        payload,
                        altact_trace_token.as_ref(),
                        atom_table,
                        identity_domain,
                    )?;
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    let token_term = decode_optional_trace_token(
                        altact_trace_token.as_ref(),
                        atom_table,
                        identity_domain,
                    )?;
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    let reason_term = decode_exit_reason(payload, atom_table, identity_domain)?;
                    inbox.push(DistEvent::Exit {
                        to: normalized_to,
                        from: exit_from
                            .as_ref()
                            .expect("exit sender classified above")
                            .clone(),
                        #[cfg(feature = "term-heap-kernel-migration")]
                        envelope,
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        reason: transfer_term(reason_term),
                        link_exit: false, // EXIT2 semantics: direct, not link-propagated
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        trace_token: token_term.map(transfer_term),
                    });
                    Ok(true)
                }
                // Name-targeted exit: the collect path has no resident
                // authority, so it cannot resolve the name. Push
                // DistEvent::RegExit; the
                // scheduler drain resolves `name` via whereis and pushes the
                // exit (or drops if the name names no live local pid -- OTP
                // drops, no noproc reply). EXIT2 semantics (not link-propagated).
                //
                // OTP: dist.c:2654-2683 (NAME flag -> whereis; drop if not an
                // internal pid; EXIT flag -> erts_proc_sig_send_dist_exit).
                (true, AltactTarget::Name(name)) => {
                    // Same single opcode-level token the pid-targeted exit
                    // installs: `erts_proc_sig_send_dist_exit` receives it for
                    // every target form.
                    #[cfg(feature = "term-heap-kernel-migration")]
                    let envelope = compile_selected_exit_envelope(
                        payload,
                        altact_trace_token.as_ref(),
                        atom_table,
                        identity_domain,
                    )?;
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    let token_term = decode_optional_trace_token(
                        altact_trace_token.as_ref(),
                        atom_table,
                        identity_domain,
                    )?;
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    let reason_term = decode_exit_reason(payload, atom_table, identity_domain)?;
                    inbox.push(DistEvent::RegExit {
                        name: name.as_str().to_owned(),
                        from: exit_from
                            .as_ref()
                            .expect("exit sender classified above")
                            .clone(),
                        #[cfg(feature = "term-heap-kernel-migration")]
                        envelope,
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        reason: transfer_term(reason_term),
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        trace_token: token_term.map(transfer_term),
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
                    #[cfg(feature = "term-heap-kernel-migration")]
                    let envelope = compile_selected_exit_envelope(
                        payload,
                        altact_trace_token.as_ref(),
                        atom_table,
                        identity_domain,
                    )?;
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    let token_term = decode_optional_trace_token(
                        altact_trace_token.as_ref(),
                        atom_table,
                        identity_domain,
                    )?;
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    let reason_term = decode_exit_reason(payload, atom_table, identity_domain)?;
                    inbox.push(DistEvent::AliasExit {
                        alias: admitted_local_ref(alias.clone(), identity_domain)?,
                        from: exit_from.expect("exit sender classified above"),
                        #[cfg(feature = "term-heap-kernel-migration")]
                        envelope,
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        reason: transfer_term(reason_term),
                        priority: *prio,
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        trace_token: token_term.map(transfer_term),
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
// apply_events_to_table: standalone ProcessTable reference application
// ---------------------------------------------------------------------------

/// Outcome of applying a batch of [`DistEvent`]s to a standalone
/// `ProcessTable` reference backend.
///
/// Carries both the wire-level reply messages that must be flushed back over
/// the connection AND a count of events that produced an observable effect.
/// The count is what callers add to the `routed` metric: deliveries, pushed
/// signals, replies, and monitor removals count; silent drops do not.
#[derive(Debug, Default)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
    /// the local child exits (the reference backend has no handle to the
    /// per-connection state).
    pub spawn_links: Vec<(DreamPid, erly_symbols::Pid)>,
    /// `(spawn_ref, local_child, remote_watcher)` monitor triples established
    /// by a `SPAWN_REQUEST` carrying the monitor option. The caller inserts
    /// each into the peer connection's `dist_monitors` so the reverse
    /// `DOP_MONITOR_P_EXIT` fires when the local child exits
    /// (`PeerConnection::notify_local_exit` drains `dist_monitors`). Parallel
    /// to `spawn_links`.
    pub spawn_monitors: Vec<(erly_symbols::Ref, DreamPid, erly_symbols::Pid)>,
    /// Registered-name monitors resolved by the compatibility router. The
    /// caller binds each ref to the selected process in its peer connection;
    /// later demonitor operations remain tied to that process even if the name
    /// is unregistered or registered to somebody else.
    pub name_monitor_binds: Vec<(erly_symbols::Ref, DreamPid)>,
    /// Initiator-side connection work confirmed by a `SPAWN_REPLY`.
    ///
    /// `apply_events_to_table` owns process state but has no connection handle,
    /// so its direct caller must execute these actions on the peer that supplied
    /// the reply. The scheduler-facing event path queues the equivalent process
    /// intents instead.
    pub spawn_reply_actions: Vec<DistSpawnReplyAction>,
}

/// Apply a batch of [`DistEvent`]s to a standalone `ProcessTable` reference
/// backend.
///
/// This is the receiving half of `collect_dist_events`: it performs
/// reference-backend mutations from retained `DistEvent` values rather than
/// reinterpreting raw wire messages.
///
/// # Return value
///
/// Returns an [`ApplyOutcome`] carrying:
///
/// - `replies`: the list of reply messages that must be sent back to the peer
///   on the same connection. Includes `DistMessage::MonitorPExit { reason:
///   noproc }` when a `MonitorP` event finds the target pid absent, and
///   `DistMessage::UnlinkIdAck` for `Unlink` events with a non-zero `id`.
/// - `delivered`: count of events that produced an observable effect (a
///   mailbox delivery, signal push, monitor-table mutation, or reply). Events
///   that were silently dropped (e.g. `Send` to a dead pid, `RegSend` to an
///   unregistered name) do not contribute.
/// - `spawn_reply_actions`: connection work confirmed by an initiator-side
///   distributed-spawn reply. Actions preserve monitor-cleanup-before-link-exit
///   ordering for late successful replies.
///
/// The caller is responsible for flushing replies and executing connection
/// actions. [`crate::PeerConnection::route_events`] does both automatically.
///
/// # Errors
///
/// This function itself does not return `Err`. ETF conversion errors that
/// surface during application are folded into the `delivered` count (a
/// dropped event is not counted). Atom-cap errors are observed at collect
/// time, not here.
///
/// # Panics
///
/// Never in practice: the two `expect("noproc is a valid atom")` calls (one
/// synthesising a `MonitorPExit` noproc reply when a `DistEvent::MonitorP`
/// target pid is absent, one for the equivalent `DistEvent::MonitorPName`
/// reply) build the `noproc` atom from `Atom::from_utf8(b"noproc")`, which
/// only fails on invalid UTF-8; the literal always is. The `MonitorPName`
/// arm also re-encodes the wire-decoded registered name as an atom via
/// `Atom::from_utf8(name.as_bytes())`, falling back to the atom `undefined`
/// (`.unwrap()`) if that fails; `name` is a `String` (already valid UTF-8),
/// so only OTP's 255-character atom cap could trip it, and ETF decoding
/// already rejects an over-cap atom before the event reaches this function.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn apply_events_to_table(
    events: Vec<DistEvent>,
    table: &mut ProcessTable,
    atom_table: &Arc<AtomTable>,
) -> ApplyOutcome {
    // Invariant: every local pid/ref in a `DistEvent` has already been
    // classified by the receiving inbox's exact VM identity domain. Applying
    // an event projects the retained wrapper only at table/signal APIs; it
    // must never rewrite visible node or creation fields to manufacture local
    // authority.
    let mut outcome = ApplyOutcome::default();
    for event in events {
        match event {
            DistEvent::Send {
                to,
                msg,
                trace_token,
            } => {
                // `to` retained exact-current provenance at collect time.
                // `deliver_external_user` validates that wrapper against the
                // standalone table and returns true when the pid is live. False
                // is a silent drop (dead pid) and does not count as routed.
                //
                // Inbound `DOP_SEND` (op 2) / `DOP_SEND_TT` (op 12) is a USER
                // message: `deliver_external_user` classifies the receiver's token
                // action by `trace_token`. `Some` (a `_TT` 5-tuple) INSTALLs; `None`
                // (non-`_TT`) RESETS -- OTP queues a tokenless inbound send with a
                // `NIL` token (`dist.c:2493`), so a token-holding receiver resets to
                // `[]` on receive, never PRESERVES (the #96a residual).
                if table.deliver_external_user(
                    &to,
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
                // `target` is a provenance-bearing `dreamvm_term::Pid` from
                // `RegName::Pid`.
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
                // is pushed onto the local target. `registered_name` validates
                // the retained DREAM pid wrapper. Enable with:
                //   DREAM_LOG=dreamvm_distribution::exit_to=trace \
                //   DREAMVM_TRACE_EXIT_TO=<registered-name>
                if tracing::enabled!(
                    target: "dreamvm_distribution::exit_to",
                    tracing::Level::TRACE
                ) && let Ok(target_name) = std::env::var("DREAMVM_TRACE_EXIT_TO")
                {
                    let to_label = table
                        .registered_name(&to)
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
                // Exact-current locality was classified at collect time.
                let key = to.clone();
                if let Some(proc) = table.get_mut(&key) {
                    proc.push_signal(signal);
                    table.pending_wakeups.push(key);
                    outcome.delivered += 1;
                }
            }

            DistEvent::Link { to, from } => {
                // `Signal::Link.from` is `dreamvm_term::Pid`.
                let signal = Signal::Link { from: from.clone() };
                // Exact-current locality was classified at collect time.
                let key = to.clone();
                if let Some(proc) = table.get_mut(&key) {
                    proc.push_signal(signal);
                    table.pending_wakeups.push(key);
                    outcome.delivered += 1;
                } else {
                    table.pending_dist_relationship_noprocs.push(
                        PendingDistRelationshipNoproc::Link {
                            local: key,
                            remote: from,
                        },
                    );
                    outcome.delivered += 1;
                }
            }

            DistEvent::MonitorP {
                peer_node: _,
                to,
                ref_,
                by,
            } => {
                // `Signal::Monitor.ref_id` and `ref_` both retain the
                // provenance-bearing `dreamvm_term::Ref`.
                let signal = Signal::Monitor {
                    ref_id: ref_.clone(),
                    by: by.clone(),
                    registered_name: None,
                };
                // Exact-current locality was classified at collect time.
                let key = to.clone();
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
                        from: MonitorTarget::Pid(to.to_erly()),
                        to: by.to_erly(),
                        ref_: ref_.to_erly(),
                        reason: noproc,
                    });
                    // The reply is the observable routed effect.
                    outcome.delivered += 1;
                }
            }

            DistEvent::DemonitorP { to, ref_ } => {
                // Exact-current locality was classified at collect time.
                let key = to;
                if let Some(proc) = table.get_mut(&key) {
                    proc.remove_incoming_monitor(&ref_);
                    // A successful monitor removal counts as routed.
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
                    // has only a standalone ProcessTable and therefore no
                    // channel owner.
                    continue;
                };
                // Exact-current locality was classified at collect time.
                let key = to;
                if let Some(proc) = table.get_mut(&key) {
                    let object = match from {
                        DistMonitorObject::Pid(pid) => MonitorObject::Pid(pid),
                        DistMonitorObject::Name(_) => {
                            let Some((name, node)) = proc
                                .rare_opt()
                                .and_then(|rare| rare.monitors_out.get(&ref_))
                                .and_then(OutgoingMonitorTarget::name_object)
                                .map(|(name, node)| (name.clone(), node.clone()))
                            else {
                                continue;
                            };
                            MonitorObject::Name { name, node }
                        }
                    };
                    let signal = Signal::Down {
                        ref_id: ref_,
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
                // Exact-current locality was classified at collect time.
                let key = to.clone();
                if let Some(proc) = table.get_mut(&key) {
                    proc.push_signal(signal);
                    table.pending_wakeups.push(key.clone());
                    outcome.delivered += 1;
                    if id != 0 {
                        // UNLINK_ID_ACK: from = our local pid (to), to = remote (from).
                        // `DistMessage.from` and `.to` are `erly_symbols::Pid`.
                        outcome.replies.push(DistMessage::UnlinkIdAck {
                            id,
                            from: to.to_erly(),
                            to: from.to_erly(),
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
                let key = to;
                if let Some(proc) = table.get_mut(&key) {
                    proc.push_signal(signal);
                    table.pending_wakeups.push(key);
                    outcome.delivered += 1;
                }
                // Initiator gone: nothing to clear.
            }

            // SetGroupLeader -- DOP_GROUP_LEADER: update the member's GL.
            DistEvent::SetGroupLeader { to, leader } => {
                let key = to;
                if let Some(proc) = table.get_mut(&key) {
                    // Signal::SetGroupLeader is queued; drain_signals applies it.
                    proc.push_signal(dreamvm_process::signal_queue::Signal::SetGroupLeader {
                        new_leader: leader,
                    });
                    table.pending_wakeups.push(key);
                    outcome.delivered += 1;
                }
                // Dead pid: silent drop per OTP `erts_proc_sig_send_group_leader`.
            }

            // MonitorPName -- DOP_MONITOR_P with a registered-name target.
            // Resolve the name; deliver Signal::Monitor or a noproc reply.
            // Mirrors OTP dist.c:2375-2412.
            DistEvent::MonitorPName {
                peer_node,
                name,
                ref_,
                by,
            } => {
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
                    to: by.to_erly(),
                    ref_: ref_.to_erly(),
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
                            ref_id: ref_.clone(),
                            by: by.clone(),
                            registered_name: None,
                        };
                        if let Some(proc) = table.get_mut(&target) {
                            let retained_target = proc.pid.clone();
                            proc.push_signal(signal);
                            table.pending_wakeups.push(target.clone());
                            table.remember_inbound_dist_name_monitor(
                                peer_node,
                                ref_.clone(),
                                target.clone(),
                            );
                            outcome
                                .name_monitor_binds
                                .push((ref_.to_erly(), retained_target));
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
            // Resolve `alias` in the standalone ProcessTable's alias registry;
            // deliver to
            // the owning pid if found.  Silent drop if the alias was deregistered,
            // matching OTP `erts_proc_sig_send_alias_msg` (alias absent = no-op).
            //
            // OTP citation: `dist.c:2555-2576`.
            DistEvent::AliasSend {
                alias,
                msg,
                priority,
                trace_token,
            } => {
                // EEP-76: honour priority ONLY when the wire flag was set AND the
                // resolved alias is itself an active priority alias -- OTP's
                // receiver-side `prio & ERTS_ML_FLG_PRIO_ALIAS` gate
                // (`erl_proc_sig_queue.c`). A priority send to an ordinary alias
                // is an ordinary message.
                //
                // `trace_token` is the op-34 / op-37-with-TOKEN wire token; an
                // alias send is a USER message, so the receiver INSTALLs it and
                // RESETs when it is absent.
                let is_prio = priority && table.is_priority_alias(&alias);
                if let Some(owner) = table.resolve_alias(&alias)
                    && table.deliver_external_user_prio(
                        &owner,
                        msg.into_term(),
                        trace_token.map(OffHeapTerm::into_term),
                        is_prio,
                    )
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
                peer_node: _peer_node,
                request_id,
                from,
                group_leader,
                module,
                function,
                arity: _arity,
                args,
                options,
            } => {
                let from_inner = from.clone();
                let request_ref = request_id.clone();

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
                        request_id: request_id.to_erly(),
                        to: from.to_erly(),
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
                // requiring the remote parent in the standalone table and records
                // the link in the child's link set when requested.
                let reply = match table.apply_dist_spawn_request(
                    &from_inner,
                    &request_ref,
                    group_leader,
                    module_idx,
                    func_idx,
                    spawn_args,
                    options.as_term(),
                ) {
                    DistSpawnOutcome::Spawned {
                        child,
                        link_setup,
                        monitor_setup,
                    } => {
                        let retained_child = child.clone();
                        // Record the dist-side reverse-link entry so the child's
                        // death fires a DOP_EXIT back to the remote parent. The
                        // legacy single-peer path (`route_events`) owns the
                        // PeerConnection's `dist_links`; it inserts the
                        // (child, remote_parent) pair from `ApplyOutcome` after
                        // this returns because the standalone table has no
                        // handle to the connection state.
                        // Bit 0 (link_setup) per `dist.h:185`
                        // ERTS_DIST_SPAWN_FLAG_LINK.
                        if link_setup {
                            outcome
                                .spawn_links
                                .push((retained_child.clone(), from_inner.to_erly()));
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
                                request_ref.to_erly(),
                                retained_child,
                                from_inner.to_erly(),
                            ));
                        }
                        let flags_raw = u64::from(link_setup) | (u64::from(monitor_setup) << 1);
                        DistMessage::SpawnReply {
                            request_id: request_id.to_erly(),
                            to: from.to_erly(),
                            flags: SpawnReplyFlags::from_raw(flags_raw),
                            result: SpawnResult::Spawned(child.to_erly()),
                            trace_token: None,
                        }
                    }
                    DistSpawnOutcome::Failed => {
                        let system_limit = erly_symbols::Atom::from_utf8(b"system_limit")
                            .expect("system_limit is valid");
                        DistMessage::SpawnReply {
                            request_id: request_id.to_erly(),
                            to: from.to_erly(),
                            flags: SpawnReplyFlags::from_raw(0),
                            result: SpawnResult::Error(system_limit),
                            trace_token: None,
                        }
                    }
                    // An option outside the accepted set: reply `badopt` with a
                    // zero flag word and leave the connection alone. OTP's
                    // `dist_spawn_error:` path (`dist.c:2936-2977`).
                    DistSpawnOutcome::BadOpt => {
                        let badopt =
                            erly_symbols::Atom::from_utf8(b"badopt").expect("badopt is valid");
                        DistMessage::SpawnReply {
                            request_id: request_id.to_erly(),
                            to: from.to_erly(),
                            flags: SpawnReplyFlags::from_raw(0),
                            result: SpawnResult::Error(badopt),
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
                let reply = table.apply_dist_spawn_reply(DistSpawnReplyInput {
                    requester: to,
                    request_ref: request_id,
                    result: if ok {
                        DistSpawnReplyResult::Accepted(pid)
                    } else {
                        DistSpawnReplyResult::Refused(error_reason)
                    },
                    link_confirmed: link,
                    monitor_confirmed: monitor,
                });
                outcome.spawn_reply_actions.extend(reply.actions);
                if reply.delivered_to.is_some() {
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
                    &node,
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
                trace_token,
            } => {
                let Some(name_idx) = atom_table.by_name(&name) else {
                    continue;
                };
                let Some(RegName::Pid(target)) = table.whereis_name(&name_idx) else {
                    continue;
                };
                let exit_reason = term_to_exit_reason(reason_term.into_term());
                // OTP reads the op-37 token once for the whole opcode and hands
                // it to `erts_proc_sig_send_dist_exit` for every target form.
                let decoded_token = trace_token
                    .as_ref()
                    .and_then(|term| SeqTraceToken::try_from_dist_term(term.as_term()));
                let signal = Signal::Exit {
                    from,
                    reason: exit_reason,
                    link_exit: false,
                    normal_kills: false,
                    trace_token: decoded_token,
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
                trace_token,
            } => {
                let Some(owner) = table.resolve_alias(&alias) else {
                    continue;
                };
                // EEP-76: honour the wire priority flag ONLY when the resolved
                // alias is itself an active priority alias -- OTP's receiver-side
                // `prio & ERTS_ML_FLG_PRIO_ALIAS` gate (`erl_proc_sig_queue.c:4670`),
                // the exit-signal twin of the `AliasSend` priority gate above. A
                // trapping owner then gets the `{'EXIT', ...}` message in its
                // priority prefix; a non-trapping owner dies/absorbs as usual.
                let is_prio = priority && table.is_priority_alias(&alias);
                let exit_reason = term_to_exit_reason(reason_term.into_term());
                // Same opcode-level token the pid- and name-targeted arms
                // install.
                let decoded_token = trace_token
                    .as_ref()
                    .and_then(|term| SeqTraceToken::try_from_dist_term(term.as_term()));
                let signal = Signal::Exit {
                    from,
                    reason: exit_reason,
                    link_exit: false,
                    normal_kills: false,
                    trace_token: decoded_token,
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
            DistEvent::DemonitorPName {
                peer_node,
                name: _,
                ref_,
            } => {
                let Some(target) = table.cancel_inbound_dist_name_monitor(&peer_node, &ref_) else {
                    continue;
                };
                if let Some(proc) = table.get_mut(&target) {
                    proc.push_signal(Signal::Demonitor { ref_id: ref_ });
                    table.pending_wakeups.push(target);
                    outcome.delivered += 1;
                }
            }

            // These are scheduler-internal events, not decoded inbound wire
            // operations. The busy events originate on the outbound send path;
            // Node lifecycle shard events are derived from coordinator-owned
            // events so sibling schedulers can visit local state. None can
            // reach this legacy direct-apply path.
            DistEvent::BusyDistPort { .. }
            | DistEvent::SuspendDistSender { .. }
            | DistEvent::ResumeDistSenders { .. }
            | DistEvent::ResumeDistSendersShard { .. }
            | DistEvent::NodeUpShard { .. }
            | DistEvent::NodeDownShard { .. } => {}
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
/// receives `{nodeup, Node, #{connection_id => CId}}` (no `node_type`), which
/// `global`'s receive clause matches.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
    let subscribers: Vec<(DreamPid, Vec<MonitorNodesOpts>)> = table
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
/// Mirrors the scheduler's resident nodedown application.
// Mirrors every NodeDown event field at the standalone ProcessTable reference
// seam; grouping unrelated booleans only to shorten the signature obscures the
// event contract.
#[allow(clippy::too_many_arguments)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn deliver_nodedown(
    node: &erly_symbols::NodeName,
    cause: DistInboxNodeDownCause,
    is_hidden: bool,
    notify_node_observers: bool,
    link_pairs: Vec<(DreamPid, DreamPid)>,
    local_monitors: Vec<(DistMonitorRecipient, DreamRef, DistMonitorObject)>,
    table: &mut ProcessTable,
    atom_table: &Arc<AtomTable>,
) {
    table.resolve_dist_spawn_nodedown(node);
    table.drop_dist_spawn_cleanup_for_node(node);
    let reason_atom_name = cause.exit_reason_atom();
    let Ok(reason_idx) = atom_table.intern(reason_atom_name) else {
        return;
    };
    let reason_atom = Term::atom_indexed(reason_idx);

    // 1. Links -> Signal::Exit { reason: noconnection, link_exit: true }.
    // The process-owned scan covers a spawn-reply link confirmed in the same
    // event batch before daemon-side connection bookkeeping could observe it.
    let mut links = link_pairs;
    links.extend(table.remote_link_pairs(node.as_str()));
    for (local_pid, _) in &links {
        local_pid
            .local_parts(table.identity_domain())
            .expect("a recorded local distribution link belongs to this VM");
    }
    links.sort_by(|(local_a, remote_a), (local_b, remote_b)| {
        local_a
            .local_parts(table.identity_domain())
            .expect("a recorded local distribution link belongs to this VM")
            .cmp(
                &local_b
                    .local_parts(table.identity_domain())
                    .expect("a recorded local distribution link belongs to this VM"),
            )
            .then_with(|| remote_a.cmp(remote_b))
    });
    links.dedup();
    for (key, remote_pid) in links {
        let signal = Signal::Exit {
            from: remote_pid,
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
        let key = watcher;
        let object = match remote_target {
            DistMonitorObject::Pid(pid) => MonitorObject::Pid(pid),
            DistMonitorObject::Name(name) => {
                let (Ok(name), Ok(node)) =
                    (atom_table.intern(&name), atom_table.intern(node.as_str()))
                else {
                    continue;
                };
                MonitorObject::Name { name, node }
            }
        };
        let signal = Signal::Down {
            ref_id: ref_,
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
        .partition(|e| {
            NodeName::parse(e.target.node_atom().as_str()).is_ok_and(|peer| &peer == node)
        });
    table.pending_dist_monitors = keep;
    for entry in stale_pending {
        let key = entry.watcher.clone();
        let object = match entry.target {
            dreamvm_process::DistMonitorTarget::Name {
                name,
                node: target_node,
            } => {
                let (Ok(name), Ok(node)) = (
                    atom_table.intern(name.as_str()),
                    atom_table.intern(target_node.as_str()),
                ) else {
                    continue;
                };
                MonitorObject::Name { name, node }
            }
            dreamvm_process::DistMonitorTarget::Pid(pid) => MonitorObject::Pid(pid),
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
        deliver_nodedown_subscribers(node.as_str(), cause, is_hidden, table, atom_table);
        // ... and the per-node `erlang:monitor_node/{2,3}` watches, which carry
        // no Info and are consumed by firing. Gated with the subscribers: a
        // connection replacement that keeps the node observably present must
        // not report it as down on either surface.
        if let Ok(node_atom) = erly_symbols::Atom::from_utf8(node.as_str().as_bytes()) {
            table.fire_node_monitors(&node_atom);
        }
    }
}

/// Deliver `{nodedown, Node}` / `{nodedown, Node, Info}` to every
/// `monitor_nodes` subscriber.
///
/// OTP citation: `lib/kernel/src/net_kernel.erl::send_list/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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

    let subscribers: Vec<(DreamPid, Vec<MonitorNodesOpts>)> = table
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

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    use dreamvm_process::{ProcessTable, signal_queue::Signal};
    use erly_erldist::AltactTarget;
    use erly_erldist_tokio::DistMessage;
    use erly_etf::Term as EtfTerm;
    use erly_symbols::{Atom as ErlAtom, Pid as ErlPid, Ref as ErlRef};

    fn atom_table() -> Arc<AtomTable> {
        Arc::new(AtomTable::default())
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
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

    fn make_peer_ref(node: &str, n: u32) -> ErlRef {
        ErlRef::new(node.parse::<ErlAtom>().unwrap(), 0, &[n]).expect("valid peer ref")
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn spawn_pid(table: &mut ProcessTable) -> DreamPid {
        use dreamvm_process::SpawnOpts;
        table.spawn(SpawnOpts::default())
    }

    fn carrying_peer(message: &DistMessage) -> erly_symbols::NodeName {
        let source = match message {
            DistMessage::Link { from, .. }
            | DistMessage::UnlinkId { from, .. }
            | DistMessage::UnlinkIdAck { from, .. }
            | DistMessage::MonitorP { from, .. }
            | DistMessage::DemonitorP { from, .. }
            | DistMessage::Exit { from, .. }
            | DistMessage::PayloadExit { from, .. }
            | DistMessage::Exit2 { from, .. }
            | DistMessage::PayloadExit2 { from, .. } => from.node().as_str(),
            _ => "remote@host",
        };
        erly_symbols::NodeName::parse(source).expect("test peer source is a valid node")
    }

    fn collect_dist_events(
        message: &DistMessage,
        atom_table: &Arc<AtomTable>,
        inbox: &dreamvm_resources::DistInboxSender,
    ) -> Result<bool, DistError> {
        super::collect_dist_events(message, atom_table, inbox, &carrying_peer(message))
    }

    fn collect_dist_events_for_recipient(
        message: &DistMessage,
        atom_table: &Arc<AtomTable>,
        inbox: &dreamvm_resources::DistInboxSender,
        monitor_route: Option<(DreamRef, DistMonitorRecipient)>,
    ) -> Result<bool, DistError> {
        super::collect_dist_events_for_recipient(
            message,
            atom_table,
            inbox,
            &carrying_peer(message),
            monitor_route,
        )
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn off(term: dreamvm_term::Term) -> dreamvm_term::OffHeapTerm {
        dreamvm_term::OffHeapTerm::detach(&term)
    }

    /// Build a `DOP_SPAWN_REQUEST` option list of bare atoms.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn opts_list(names: &[&str]) -> dreamvm_term::Term {
        names
            .iter()
            .rev()
            .fold(dreamvm_term::Term::nil(), |acc, n| {
                dreamvm_term::Term::cons(
                    dreamvm_term::Term::atom(erly_symbols::Atom::from_utf8(n.as_bytes()).unwrap()),
                    acc,
                )
            })
    }

    fn distributed_inbox(
        node: &str,
        creation: u32,
    ) -> (
        dreamvm_resources::DistInboxSender,
        dreamvm_resources::DistInboxReceiver,
    ) {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let owner = domain
            .begin_distribution_incarnation()
            .expect("fresh test domain");
        let mut reservation = dreamvm_term::NodeIdentityReservation::exact(
            erly_symbols::NodeName::parse(node).expect("valid test node"),
            creation,
        )
        .expect("test identity is not already live");
        domain
            .activate_distribution(&owner, &mut reservation)
            .expect("activate test identity");
        dreamvm_resources::DistInbox::new_in_domain(domain)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn distributed_domain(node: &str, creation: u32) -> dreamvm_term::VmIdentityDomain {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let owner = domain
            .begin_distribution_incarnation()
            .expect("fresh test domain");
        let mut reservation = dreamvm_term::NodeIdentityReservation::exact(
            erly_symbols::NodeName::parse(node).expect("valid test node"),
            creation,
        )
        .expect("test identity is not already live");
        domain
            .activate_distribution(&owner, &mut reservation)
            .expect("activate test identity");
        domain
    }

    fn local_inbox() -> (
        dreamvm_resources::DistInboxSender,
        dreamvm_resources::DistInboxReceiver,
    ) {
        dreamvm_resources::DistInbox::new_in_domain(dreamvm_term::VmIdentityDomain::new())
    }

    // -----------------------------------------------------------------------
    // SEND routing
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // EXIT signal routing
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // LINK signal routing
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // MONITOR_P_EXIT signal routing
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // SEND wakeup propagation (must-fix 1 regression)
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // SEND_SENDER routing
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // Skipped / deferred paths
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // MONITOR_P routing
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // UNLINK_ID / UNLINK_ID_ACK routing
    // -----------------------------------------------------------------------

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

        let (tx, rx) = local_inbox();
        let result = collect_dist_events(&msg, &at, &tx);
        drop(tx);
        drop(rx);

        assert!(
            matches!(result, Err(crate::error::DistError::AtomCapExceeded { .. })),
            "SEND with novel atom to a full atom table must return AtomCapExceeded, got: {result:?}"
        );
    }

    /// `SEND` on the wire pushes exactly one `DistEvent::Send` onto the inbox.
    ///
    /// Verifies the basic collect path: ETF conversion and exact identity
    /// classification happen inside `collect_dist_events`, not in the caller.
    /// The event retains the receiving VM's local provenance and projects its
    /// live wire identity.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn collect_dist_events_pushes_send() {
        let at = atom_table();
        let pid = ErlPid::new("collect-send@host".parse().unwrap(), 1, 0, 7);

        let msg = DistMessage::Send {
            to: pid.clone(),
            message: EtfTerm::Integer(42),
            trace_token: None,
        };

        let (tx, rx) = distributed_inbox("collect-send@host", 7);
        let identity_domain = tx.identity_domain().clone();
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
        drop(tx);

        assert!(pushed, "SEND must push a DistEvent");

        let drained = rx.drain();
        assert_eq!(drained.len(), 1);
        match &drained[0] {
            dreamvm_resources::DistEvent::Send { to, msg: m, .. } => {
                assert_eq!(to.local_parts(&identity_domain), Some((1, 0)));
                assert_eq!(to.to_erly().creation(), 7, "live creation is retained");
                assert_eq!(to.to_erly().id(), pid.id(), "pid id preserved");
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn collect_dist_events_pushes_exit_with_term_reason() {
        use dreamvm_resources::DistEvent;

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
        let (tx, rx) = local_inbox();
        let pushed = collect_dist_events(&msg_link, &at, &tx).unwrap();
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
        let (tx2, rx2) = local_inbox();
        let _ = collect_dist_events(&msg_direct, &at, &tx2);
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
    // Exact-classification boundary in apply_events_to_table
    // -----------------------------------------------------------------------

    /// `apply_events_to_table` consumes a retained local wrapper directly.
    ///
    /// The apply side must not infer authority from the wrapper's visible node
    /// or creation. This test mints the event target from the same domain as the
    /// standalone table and confirms delivery through the exact local capability.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn apply_events_to_table_does_not_double_strip() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let mut table = process_table(&at);
        let dream_pid = spawn_pid(&mut table);

        let event = DistEvent::Send {
            to: dream_pid.clone(),
            msg: off(dreamvm_term::Term::int(77)),
            trace_token: None,
        };

        let outcome = apply_events_to_table(vec![event], &mut table, &at);
        assert!(outcome.replies.is_empty(), "Send should produce no replies");
        assert_eq!(
            outcome.delivered, 1,
            "live-pid Send must count toward delivered"
        );

        let proc = table.get(&dream_pid).unwrap();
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

        let (tx, rx) = local_inbox();
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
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
    /// A silent drop must not inflate the `routed` metric in `route_events`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn apply_send_to_dead_pid_does_not_count_as_delivered() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::Pid as DreamPid;

        let at = atom_table();
        let mut table = process_table(&at);
        let dead = make_erl_pid("nonode@nohost");

        let event = DistEvent::Send {
            to: DreamPid::external(dead),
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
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

    /// `MonitorP` against a dead pid synthesises a `noproc` reply and counts
    /// the reply as a routed effect.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn apply_monitor_p_noproc_reply_counts_as_delivered() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::Pid as DreamPid;

        let at = atom_table();
        let mut table = process_table(&at);
        let dead = make_erl_pid("nonode@nohost");
        let watcher = make_erl_pid("remote@host");
        let ref_ = make_erl_ref(99);

        let event = DistEvent::MonitorP {
            peer_node: erly_symbols::NodeName::parse("remote@host").unwrap(),
            to: DreamPid::external(dead),
            ref_: DreamRef::external(ref_),
            by: DreamPid::external(watcher),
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn apply_monitor_p_name_noproc_reply_uses_name_as_watched() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::Pid as DreamPid;

        let at = atom_table();
        let mut table = process_table(&at);
        let watcher = make_erl_pid("remote@host");
        let ref_ = make_erl_ref(123);

        let event = DistEvent::MonitorPName {
            peer_node: erly_symbols::NodeName::parse("remote@host").unwrap(),
            name: "absent_name".to_string(),
            ref_: DreamRef::external(ref_),
            by: DreamPid::external(watcher.clone()),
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

    /// `DemonitorP` against a live local pid removes the monitor and counts as
    /// delivered.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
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
            .insert(
                DreamRef::external(ref_.clone()),
                DreamPid::external(watcher),
            );

        let event = DistEvent::DemonitorP {
            to: watched.clone(),
            ref_: DreamRef::external(ref_.clone()),
        };

        let outcome = apply_events_to_table(vec![event], &mut table, &at);
        assert_eq!(outcome.delivered, 1, "DemonitorP on live pid counts");
        assert!(
            !table
                .get(&watched)
                .unwrap()
                .rare_opt()
                .is_some_and(|r| r.monitors_in.contains_key(&DreamRef::external(ref_))),
            "monitor entry must be removed"
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn external_equal_visible_demonitor_cannot_remove_internal_monitor() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let mut table = process_table(&at);
        let watched = spawn_pid(&mut table);
        let watcher = make_erl_pid("watcher@host");
        let internal_ref = table
            .identity_domain()
            .mint_ref([777, 0, 0])
            .expect("test local ref");
        let external_collision = DreamRef::external(internal_ref.to_erly());
        assert!(internal_ref.is_internal());
        assert!(!external_collision.is_internal());
        assert_eq!(
            internal_ref, external_collision,
            "BEAM term equality is visible; authority checks must retain provenance"
        );

        table
            .get_mut(&watched)
            .unwrap()
            .rare_mut()
            .monitors_in
            .insert(internal_ref.clone(), DreamPid::external(watcher));

        let event = DistEvent::DemonitorP {
            to: table.resident_pid(&watched).expect("live local pid"),
            ref_: external_collision,
        };
        apply_events_to_table(vec![event], &mut table, &at);

        assert!(
            table
                .get(&watched)
                .and_then(|process| process.rare_opt())
                .is_some_and(|rare| rare.monitors_in.contains_key(&internal_ref)),
            "visible equality must not grant an External ref authority over an Internal monitor"
        );
    }

    /// End-to-end: MONITOR_P followed by DEMONITOR_P preserves the peer-minted
    /// reference as External and removes that same external key.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn collect_then_apply_demonitor_p_removes_same_external_ref() {
        let at = atom_table();
        let identity_domain = distributed_domain("demonitor-apply@host", 7);
        let mut table = ProcessTable::new_in_domain(Arc::clone(&at), identity_domain.clone());
        let watched = spawn_pid(&mut table);
        let watcher = make_erl_pid("watcher@host");

        let peer_ref = ErlRef::new("watcher@host".parse().unwrap(), 7, &[321]).unwrap();
        table
            .get_mut(&watched)
            .unwrap()
            .rare_mut()
            .monitors_in
            .insert(
                DreamRef::external(peer_ref.clone()),
                DreamPid::external(watcher),
            );

        let watched_wire = ErlPid::new(watched.node_atom(), watched.id(), watched.serial(), 7);

        let msg = DistMessage::DemonitorP {
            from: make_erl_pid("watcher@host"),
            to: MonitorTarget::Pid(watched_wire),
            ref_: peer_ref.clone(),
        };

        let (tx, rx) = dreamvm_resources::DistInbox::new_in_domain(identity_domain);
        assert!(collect_dist_events(&msg, &at, &tx).unwrap());
        drop(tx);

        let outcome = apply_events_to_table(rx.drain(), &mut table, &at);
        assert_eq!(
            outcome.delivered, 1,
            "the matching external-ref demonitor must remove the monitor"
        );
        assert!(
            !table
                .get(&watched)
                .unwrap()
                .rare_opt()
                .is_some_and(|r| r.monitors_in.contains_key(&DreamRef::external(peer_ref))),
            "the peer's external monitor entry must be removed"
        );
    }

    /// End-to-end: a cross-node ALIAS_SEND whose alias ref was minted
    /// creation-0 and bounced back stamped delivers to the alias owner. Before
    /// normalization the wire alias ref (creation N) missed the creation-0
    /// `alias_table` key and the message was silently dropped.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn collect_then_apply_alias_send_delivers_via_wire_round_tripped_ref() {
        let at = atom_table();
        let identity_domain = distributed_domain("alias-apply@host", 7);
        let mut table = ProcessTable::new_in_domain(Arc::clone(&at), identity_domain.clone());
        let owner = spawn_pid(&mut table);

        // The alias was registered keyed on the creation-0 mint shape.
        let minted_alias = table
            .identity_domain()
            .mint_ref([654, 0, 0])
            .expect("test local alias");
        let exact_owner = table.resident_pid(&owner).expect("live local owner");
        assert!(table.insert_alias(minted_alias.clone(), exact_owner));

        // The peer bounces back the alias ref stamped with the EPMD creation.
        let wire_alias = ErlRef::new(owner.node_atom(), 7, minted_alias.ids()).unwrap();

        let msg = DistMessage::AliasSend {
            from: make_erl_pid("sender@host"),
            alias: wire_alias,
            message: EtfTerm::Integer(7),
            trace_token: None,
        };

        let (tx, rx) = dreamvm_resources::DistInbox::new_in_domain(identity_domain);
        assert!(collect_dist_events(&msg, &at, &tx).unwrap());
        drop(tx);

        let outcome = apply_events_to_table(rx.drain(), &mut table, &at);
        assert_eq!(
            outcome.delivered, 1,
            "the bounced-ref alias send must resolve the owner and deliver"
        );
    }

    /// `DemonitorP` against a dead pid does NOT count (no-op per OTP).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn apply_demonitor_p_to_dead_pid_does_not_count() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

        let at = atom_table();
        let mut table = process_table(&at);
        let dead = make_erl_pid("nonode@nohost");
        let ref_ = make_erl_ref(7);

        let event = DistEvent::DemonitorP {
            to: DreamPid::external(dead),
            ref_: DreamRef::external(ref_),
        };

        let outcome = apply_events_to_table(vec![event], &mut table, &at);
        assert_eq!(outcome.delivered, 0);
    }

    // -----------------------------------------------------------------------
    // S2 audit: term_to_exit_reason / etf_term_to_exit_reason parity
    // -----------------------------------------------------------------------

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
        use dreamvm_resources::DistEvent;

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

        let (tx, rx) = local_inbox();
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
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

    /// `LINK` on the wire classifies an exact-current local target into the
    /// receiving VM's identity domain.
    ///
    /// OTP: `dist.c case DOP_LINK` -- `erts_proc_sig_send_link`.
    /// The local pid (`to`) retains its wire incarnation while the wrapper
    /// carries the capability needed by the scheduler's resident lookup.
    #[test]
    fn collect_link_classifies_exact_current_local_target() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let to_with_creation = ErlPid::new("link-target@host".parse().unwrap(), 41, 3, 7);
        let from = make_erl_pid("remote@host");

        let msg = DistMessage::Link {
            from: from.clone(),
            to: to_with_creation.clone(),
        };

        let (tx, rx) = distributed_inbox("link-target@host", 7);
        let identity_domain = tx.identity_domain().clone();
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
        drop(tx);

        assert!(pushed, "LINK must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::Link { to, from: f } => {
                assert_eq!(
                    to.local_parts(&identity_domain),
                    Some((41, 3)),
                    "exact-current target must carry local authority"
                );
                assert_eq!(to.to_erly(), to_with_creation, "wire pid preserved");
                assert_eq!(f.to_erly(), from, "from pid preserved");
            }
            other => panic!("expected DistEvent::Link; got {other:?}"),
        }
    }

    /// `UNLINK_ID` on the wire pushes a `DistEvent::Unlink` with the correct
    /// `id` and an exact-current local target capability.
    ///
    /// OTP `dist.c:2283-2311`: `UNLINK_ID` carries a correlation `id` used
    /// by the ack protocol.
    #[test]
    fn collect_unlink_id_classifies_exact_current_local_target() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let to_with_creation = ErlPid::new("unlink-target@host".parse().unwrap(), 42, 4, 5);
        let from = make_erl_pid("remote@host");

        let msg = DistMessage::UnlinkId {
            id: 42,
            from: from.clone(),
            to: to_with_creation.clone(),
        };

        let (tx, rx) = distributed_inbox("unlink-target@host", 5);
        let identity_domain = tx.identity_domain().clone();
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
        drop(tx);

        assert!(pushed, "UNLINK_ID must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::Unlink { to, from: f, id } => {
                assert_eq!(*id, 42, "correlation id must be preserved");
                assert_eq!(
                    to.local_parts(&identity_domain),
                    Some((42, 4)),
                    "exact-current target must carry local authority"
                );
                assert_eq!(to.to_erly(), to_with_creation, "wire pid preserved");
                assert_eq!(f.to_erly(), from, "from pid preserved");
            }
            other => panic!("expected DistEvent::Unlink; got {other:?}"),
        }
    }

    /// `MONITOR_P` with a pid target pushes a `DistEvent::MonitorP` whose
    /// exact-current local target retains VM authority.
    ///
    /// OTP `dist.c case DOP_MONITOR_P` (line 2340).
    #[test]
    fn collect_monitor_p_pid_target_classifies_local_target() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let target_with_creation = ErlPid::new("monitor-target@host".parse().unwrap(), 43, 5, 3);
        let watcher = make_erl_pid("watcher@host");
        let ref_ = make_erl_ref(55);

        let msg = DistMessage::MonitorP {
            from: watcher.clone(),
            to: MonitorTarget::Pid(target_with_creation.clone()),
            ref_: ref_.clone(),
        };

        let (tx, rx) = distributed_inbox("monitor-target@host", 3);
        let identity_domain = tx.identity_domain().clone();
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
        drop(tx);

        assert!(pushed, "MONITOR_P with pid target must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::MonitorP {
                to, ref_: r, by, ..
            } => {
                assert_eq!(
                    to.local_parts(&identity_domain),
                    Some((43, 5)),
                    "exact-current target must carry local authority"
                );
                assert_eq!(to.to_erly(), target_with_creation, "wire pid preserved");
                assert_eq!(r.to_erly(), ref_, "monitor ref preserved");
                assert_eq!(by.to_erly(), watcher, "watcher pid preserved");
            }
            other => panic!("expected DistEvent::MonitorP; got {other:?}"),
        }
    }

    /// `MONITOR_P` with a name target pushes a `DistEvent::MonitorPName`.
    ///
    /// Name-targeted monitors are forwarded as `MonitorPName` for the
    /// scheduler to resolve because collection has no resident authority.
    ///
    /// OTP `dist.c:2375-2378`: `is_atom(watched)` branch.
    #[test]
    fn collect_monitor_p_name_target_pushes_monitor_p_name_event() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let watcher = make_erl_pid("watcher@host");
        let ref_ = make_peer_ref("watcher@host", 56);

        let msg = DistMessage::MonitorP {
            from: watcher.clone(),
            to: MonitorTarget::Name(ErlAtom::from_utf8(b"some_name").unwrap()),
            ref_: ref_.clone(),
        };

        let (tx, rx) = local_inbox();
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
        drop(tx);

        assert!(pushed, "MONITOR_P with name target must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::MonitorPName {
                name, ref_: r, by, ..
            } => {
                assert_eq!(name, "some_name", "name string preserved");
                assert_eq!(r.to_erly(), ref_, "monitor ref preserved");
                assert_eq!(by.to_erly(), watcher, "watcher pid preserved");
            }
            other => panic!("expected DistEvent::MonitorPName; got {other:?}"),
        }
    }

    /// `DEMONITOR_P` with a pid target pushes a `DistEvent::DemonitorP` whose
    /// exact-current local target retains VM authority.
    ///
    /// OTP `dist.c:2433-2434` (case DOP_DEMONITOR_P).
    #[test]
    fn collect_demonitor_p_pid_target_classifies_local_target() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let watched_with_creation = ErlPid::new("demonitor-target@host".parse().unwrap(), 44, 6, 9);
        let watcher = make_erl_pid("watcher@host");
        let ref_ = make_erl_ref(64);

        let msg = DistMessage::DemonitorP {
            from: watcher,
            to: MonitorTarget::Pid(watched_with_creation.clone()),
            ref_: ref_.clone(),
        };

        let (tx, rx) = distributed_inbox("demonitor-target@host", 9);
        let identity_domain = tx.identity_domain().clone();
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
        drop(tx);

        assert!(pushed, "DEMONITOR_P with pid target must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::DemonitorP { to, ref_: r } => {
                assert_eq!(
                    to.local_parts(&identity_domain),
                    Some((44, 6)),
                    "exact-current target must carry local authority"
                );
                assert_eq!(to.to_erly(), watched_with_creation, "wire pid preserved");
                assert_eq!(r.to_erly(), ref_, "monitor ref preserved");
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
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let watcher = make_erl_pid("watcher@host");
        let ref_ = make_peer_ref("watcher@host", 65);

        let msg = DistMessage::DemonitorP {
            from: watcher,
            to: MonitorTarget::Name(ErlAtom::from_utf8(b"some_name").unwrap()),
            ref_: ref_.clone(),
        };

        let (tx, rx) = local_inbox();
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
        drop(tx);

        assert!(pushed, "DEMONITOR_P with name target must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::DemonitorPName { name, ref_: r, .. } => {
                assert_eq!(name, "some_name", "name string preserved");
                assert_eq!(r.to_erly(), ref_, "monitor ref preserved");
            }
            other => panic!("expected DistEvent::DemonitorPName; got {other:?}"),
        }
    }

    /// ALTACT_SIG_SEND with is_exit=true + Pid target forwards the wire token.
    ///
    /// OTP passes `token` to `erts_proc_sig_send_dist_exit` for every op-37
    /// target form, so a pid-targeted altact exit installs the token exactly
    /// like `DOP_EXIT2_TT` does (`dist.c` `case DOP_ALTACT_SIG_SEND`).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn collect_altact_pid_exit_forwards_the_wire_trace_token() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let mut table = process_table(&at);
        let target = spawn_pid(&mut table);
        let sender = make_erl_pid("sender@host");

        // {Flags, Label, Serial, Sender, LastCnt} per erl_process.h.
        let token = EtfTerm::Tuple(vec![
            EtfTerm::SmallInteger(0x03),
            EtfTerm::SmallInteger(77),
            EtfTerm::SmallInteger(4),
            EtfTerm::Pid(sender.clone()),
            EtfTerm::SmallInteger(3),
        ]);
        let msg = DistMessage::AltactSigSend {
            from: sender.clone(),
            to: AltactTarget::Pid(target.to_erly()),
            is_exit: true,
            prio: false,
            payload: EtfTerm::Atom(ErlAtom::from_utf8(b"shutdown").unwrap()),
            trace_token: Some(token),
        };

        let (tx, rx) = local_inbox();
        assert!(collect_dist_events(&msg, &at, &tx).unwrap());
        drop(tx);

        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::Exit {
                trace_token: Some(token),
                link_exit,
                ..
            } => {
                assert!(!link_exit, "an altact exit keeps EXIT2 semantics");
                let ReprView::Tuple(fields) = token.as_term().view() else {
                    panic!("a seq_trace token decodes as a 5-tuple");
                };
                assert_eq!(fields.len(), 5);
                assert_eq!(fields[1].as_int(), Some(77), "token label preserved");
                assert_eq!(fields[2].as_int(), Some(4), "token serial preserved");
            }
            other => panic!("expected DistEvent::Exit carrying the token; got {other:?}"),
        }
    }

    /// The op-37 TOKEN flag is read once for the whole opcode and applies to
    /// every target form, not just the pid one.
    ///
    /// `dist.c`'s `case DOP_ALTACT_SIG_SEND` reads `token = tuple[5]` before it
    /// looks at `ERTS_DOP_ALTACT_SIG_FLG_ALIAS` / `_NAME` and passes that one
    /// `token` to `erts_proc_sig_send_dist_exit` or
    /// `erts_proc_sig_send_dist_altact_msg` whichever branch it takes. DREAM
    /// forwarded it only for the pid-targeted arms; the name-exit, alias-exit
    /// and alias-message arms dropped it on the floor.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn collect_altact_forwards_the_wire_trace_token_for_every_target_form() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let sender = make_erl_pid("sender@host");
        let alias_ref = make_erl_ref(55);

        // {Flags, Label, Serial, Sender, LastCnt} per erl_process.h.
        let token = || {
            EtfTerm::Tuple(vec![
                EtfTerm::SmallInteger(0x03),
                EtfTerm::SmallInteger(77),
                EtfTerm::SmallInteger(4),
                EtfTerm::Pid(sender.clone()),
                EtfTerm::SmallInteger(3),
            ])
        };

        // Assert the decoded token on whichever variant the arm produced.
        fn assert_token(event: &DistEvent) {
            let carried = match event {
                DistEvent::RegExit { trace_token, .. }
                | DistEvent::AliasExit { trace_token, .. }
                | DistEvent::AliasSend { trace_token, .. } => trace_token.as_ref(),
                other => panic!("unexpected event shape: {other:?}"),
            };
            let carried = carried.expect("the TOKEN-flagged control tuple carries a token");
            let ReprView::Tuple(fields) = carried.as_term().view() else {
                panic!("a seq_trace token decodes as a 5-tuple");
            };
            assert_eq!(fields.len(), 5);
            assert_eq!(fields[1].as_int(), Some(77), "token label preserved");
            assert_eq!(fields[2].as_int(), Some(4), "token serial preserved");
        }

        let forms = [
            // is_exit, target
            (
                true,
                AltactTarget::Name(ErlAtom::from_utf8(b"myserver").unwrap()),
            ),
            (true, AltactTarget::Alias(alias_ref.clone())),
            (false, AltactTarget::Alias(alias_ref.clone())),
        ];
        for (is_exit, to) in forms {
            let msg = DistMessage::AltactSigSend {
                from: sender.clone(),
                to,
                is_exit,
                prio: false,
                payload: EtfTerm::Atom(ErlAtom::from_utf8(b"shutdown").unwrap()),
                trace_token: Some(token()),
            };
            let (tx, rx) = local_inbox();
            assert!(collect_dist_events(&msg, &at, &tx).unwrap());
            drop(tx);
            let events = rx.drain();
            assert_eq!(events.len(), 1);
            assert_token(&events[0]);
        }
    }

    /// The legacy `DOP_ALIAS_SEND_TT` (op 34) carries `token = tuple[4]`, which
    /// reaches `erts_proc_sig_send_dist_altact_msg` exactly as the op-37 TOKEN
    /// flag does. DREAM decoded op 34 into a `DistEvent::AliasSend` that had no
    /// token field at all.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn collect_alias_send_tt_forwards_the_wire_trace_token() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let sender = make_erl_pid("sender@host");

        let msg = DistMessage::AliasSend {
            from: sender.clone(),
            alias: make_erl_ref(56),
            message: EtfTerm::Integer(42),
            trace_token: Some(EtfTerm::Tuple(vec![
                EtfTerm::SmallInteger(0x03),
                EtfTerm::SmallInteger(77),
                EtfTerm::SmallInteger(4),
                EtfTerm::Pid(sender),
                EtfTerm::SmallInteger(3),
            ])),
        };

        let (tx, rx) = local_inbox();
        assert!(collect_dist_events(&msg, &at, &tx).unwrap());
        drop(tx);

        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::AliasSend {
                trace_token: Some(token),
                ..
            } => {
                let ReprView::Tuple(fields) = token.as_term().view() else {
                    panic!("a seq_trace token decodes as a 5-tuple");
                };
                assert_eq!(fields.len(), 5);
                assert_eq!(fields[1].as_int(), Some(77), "token label preserved");
            }
            other => panic!("expected DistEvent::AliasSend carrying the token; got {other:?}"),
        }
    }

    /// ALTACT_SIG_SEND with is_exit=true + Name target pushes a
    /// `DistEvent::RegExit` carrying the name + sender + reason for the
    /// scheduler drain to resolve because collection has no resident authority.
    ///
    /// OTP: dist.c:2654-2683 (NAME flag -> whereis; EXIT flag ->
    /// erts_proc_sig_send_dist_exit).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn collect_altact_name_exit_pushes_reg_exit_event() {
        use dreamvm_resources::DistEvent;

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

        let (tx, rx) = local_inbox();
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
        drop(tx);

        assert!(pushed, "ALTACT name-exit must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::RegExit {
                name, from, reason, ..
            } => {
                assert_eq!(name, "myserver", "name preserved");
                assert_eq!(from.to_erly(), sender, "sender pid preserved");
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn collect_altact_alias_exit_pushes_alias_exit_event() {
        use dreamvm_resources::DistEvent;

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

        let (tx, rx) = local_inbox();
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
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
                ..
            } => {
                assert_eq!(alias.to_erly(), alias_ref, "alias ref preserved");
                assert_eq!(from.to_erly(), sender, "sender pid preserved");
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
    // OTP classifies a decoded ref as internal only when its node and creation
    // exactly match the current VM incarnation (`dec_is_this_node`,
    // `external.c:3107`). DREAM makes that classification at this inbox-bound
    // collect seam. Exact-current alias rights retain the receiving VM domain;
    // stale and foreign refs remain external.

    /// Build the source-erased ref shape a peer sends over distribution.
    fn wire_round_tripped_ref(local_node: &str, creation: u32, id: u32) -> ErlRef {
        let node = local_node.parse::<ErlAtom>().unwrap();
        ErlRef::new(node, creation, &[id]).expect("valid ref")
    }

    /// `DEMONITOR_P` carries the remote monitor initiator's ref. It remains
    /// External even when its visible node/creation equals this VM.
    #[test]
    fn collect_demonitor_p_preserves_remote_ref_as_external() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let watched = ErlPid::new("demonitor-p@host".parse().unwrap(), 1, 0, 7);
        let watcher = make_erl_pid("watcher@host");
        // local_creation = 7 (the current EPMD incarnation); the inbound ref was
        // stamped with creation 7 on the way out and bounced back.
        let wire_ref = wire_round_tripped_ref("demonitor-p@host", 7, 64);

        let msg = DistMessage::DemonitorP {
            from: watcher,
            to: MonitorTarget::Pid(watched),
            ref_: wire_ref.clone(),
        };

        let (tx, rx) = distributed_inbox("demonitor-p@host", 7);
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
        drop(tx);

        assert!(pushed, "DEMONITOR_P must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::DemonitorP { ref_: r, .. } => {
                assert!(!r.is_internal());
                assert_eq!(r.to_erly().creation(), 7);
                assert_eq!(r.to_erly().ids(), &[64], "ref id words preserved");
            }
            other => panic!("expected DistEvent::DemonitorP; got {other:?}"),
        }
    }

    /// The name-target form preserves the same remote authority rule.
    #[test]
    fn collect_demonitor_p_name_preserves_remote_ref_as_external() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let watcher = make_erl_pid("watcher@host");
        let wire_ref = wire_round_tripped_ref("demonitor-name@host", 7, 65);

        let msg = DistMessage::DemonitorP {
            from: watcher,
            to: MonitorTarget::Name(ErlAtom::from_utf8(b"named_server").unwrap()),
            ref_: wire_ref.clone(),
        };

        let (tx, rx) = distributed_inbox("demonitor-name@host", 7);
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
        drop(tx);

        assert!(pushed, "DEMONITOR_P name target must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::DemonitorPName { ref_: r, .. } => {
                assert!(!r.is_internal());
                assert_eq!(r.to_erly().creation(), 7);
                assert_eq!(r.to_erly().ids(), &[65], "ref id words preserved");
            }
            other => panic!("expected DistEvent::DemonitorPName; got {other:?}"),
        }
    }

    /// A monitor ref owned by another node stays external even when its
    /// creation happens to equal this node's creation. Creation values are
    /// scoped by node name; stripping on the number alone aliases incarnations.
    #[test]
    fn collect_demonitor_preserves_foreign_ref_with_equal_creation() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let watcher = make_erl_pid("origin@host");
        let wire_ref = wire_round_tripped_ref("origin@host", 7, 66);
        let msg = DistMessage::DemonitorP {
            from: watcher,
            to: MonitorTarget::Name(ErlAtom::from_utf8(b"named_server").unwrap()),
            ref_: wire_ref.clone(),
        };

        let (tx, rx) = distributed_inbox("receiver@host", 7);
        assert!(collect_dist_events(&msg, &at, &tx).unwrap());
        drop(tx);

        assert!(matches!(
            rx.drain().as_slice(),
            [DistEvent::DemonitorPName { ref_, .. }] if ref_.to_erly() == wire_ref
        ));
    }

    /// `DOP_ALIAS_SEND` classifies an exact-current local alias into the
    /// receiving VM's identity domain before pushing `AliasSend`.
    #[test]
    fn collect_alias_send_classifies_exact_current_local_ref() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let sender = make_erl_pid("sender@host");
        let wire_ref = wire_round_tripped_ref("alias-send@host", 7, 88);

        let msg = DistMessage::AliasSend {
            from: sender,
            alias: wire_ref.clone(),
            message: EtfTerm::Integer(42),
            trace_token: None,
        };

        let (tx, rx) = distributed_inbox("alias-send@host", 7);
        let identity_domain = tx.identity_domain().clone();
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
        drop(tx);

        assert!(pushed, "ALIAS_SEND must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::AliasSend { alias, .. } => {
                assert_eq!(alias.local_parts(&identity_domain), Some(&[88, 0, 0][..]));
                assert_eq!(alias.to_erly().creation(), 7, "live wire identity projects");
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn collect_altact_alias_message_carries_priority_flag() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let sender = make_erl_pid("sender@host");
        let wire_ref = wire_round_tripped_ref("altact-msg@host", 7, 88);

        // op 37, alias target, PRIO flag set.
        let prio_msg = DistMessage::AltactSigSend {
            from: sender.clone(),
            to: AltactTarget::Alias(wire_ref.clone()),
            is_exit: false,
            prio: true,
            payload: EtfTerm::Integer(42),
            trace_token: None,
        };
        let (tx, rx) = distributed_inbox("altact-msg@host", 7);
        let identity_domain = tx.identity_domain().clone();
        assert!(collect_dist_events(&prio_msg, &at, &tx).unwrap());
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::AliasSend {
                alias, priority, ..
            } => {
                assert!(*priority, "PRIO flag must plumb through to DistEvent");
                assert_eq!(alias.local_parts(&identity_domain), Some(&[88, 0, 0][..]));
                assert_eq!(alias.to_erly().creation(), 7, "live wire identity projects");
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
        assert!(collect_dist_events(&plain, &at, &tx).unwrap());
        drop(tx);
        let events = rx.drain();
        match &events[0] {
            DistEvent::AliasSend { priority, .. } => {
                assert!(!*priority, "no PRIO flag -> ordinary alias send")
            }
            other => panic!("expected DistEvent::AliasSend; got {other:?}"),
        }
    }

    /// ALTACT alias-targeted EXIT classifies an exact-current local alias
    /// before pushing `AliasExit`, so the drain can resolve VM-owned rights.
    #[test]
    fn collect_altact_alias_exit_classifies_exact_current_local_ref() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let sender = make_erl_pid("sender@host");
        let wire_ref = wire_round_tripped_ref("altact-exit@host", 7, 99);

        let msg = DistMessage::AltactSigSend {
            from: sender,
            to: AltactTarget::Alias(wire_ref.clone()),
            is_exit: true,
            prio: false,
            payload: EtfTerm::Atom(ErlAtom::from_utf8(b"kill").unwrap()),
            trace_token: None,
        };

        let (tx, rx) = distributed_inbox("altact-exit@host", 7);
        let identity_domain = tx.identity_domain().clone();
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
        drop(tx);

        assert!(pushed, "ALTACT alias-exit must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::AliasExit { alias, .. } => {
                assert_eq!(alias.local_parts(&identity_domain), Some(&[99, 0, 0][..]));
                assert_eq!(alias.to_erly().creation(), 7, "live wire identity projects");
            }
            other => panic!("expected DistEvent::AliasExit; got {other:?}"),
        }
    }

    /// A ref carrying a creation that does not match the current incarnation
    /// remains external and cannot acquire live local monitor/alias rights.
    #[test]
    fn collect_demonitor_p_leaves_stale_incarnation_ref_external() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let watched = ErlPid::new("stale-ref@host".parse().unwrap(), 1, 0, 7);
        let watcher = make_erl_pid("watcher@host");
        // Inbound creation 3 while the current incarnation is 7: stale.
        let stale_ref = wire_round_tripped_ref("stale-ref@host", 3, 64);

        let msg = DistMessage::DemonitorP {
            from: watcher,
            to: MonitorTarget::Pid(watched),
            ref_: stale_ref.clone(),
        };

        let (tx, rx) = distributed_inbox("stale-ref@host", 7);
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
        drop(tx);

        assert!(pushed, "DEMONITOR_P still pushes (lookup miss is a no-op)");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::DemonitorP { ref_: r, .. } => {
                assert_eq!(
                    r.to_erly().creation(),
                    3,
                    "stale-incarnation ref must preserve its wire creation"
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn collect_monitor_p_exit_pushes_monitor_p_exit_event_with_raw_term_reason() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::ReprView;

        let at = atom_table();
        let (tx, rx) = local_inbox();
        let local_watcher = tx
            .identity_domain()
            .mint_pid(45, 0)
            .expect("valid local watcher");
        let remote_watched = make_erl_pid("remote@host");
        let ref_ = make_erl_ref(77);

        let msg = DistMessage::MonitorPExit {
            from: MonitorTarget::Pid(remote_watched.clone()),
            to: local_watcher.to_erly(),
            ref_: ref_.clone(),
            reason: EtfTerm::Atom(ErlAtom::from_utf8(b"normal").unwrap()),
        };

        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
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
                    &DistMonitorRecipient::Process(local_watcher),
                    "exact-current watcher keeps ordinary process delivery"
                );
                assert_eq!(r.to_erly(), ref_, "monitor ref preserved");
                assert_eq!(
                    from,
                    &DistMonitorObject::Pid(DreamPid::external(remote_watched)),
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
        use dreamvm_resources::{DistEvent, DistMonitorObject};

        let at = atom_table();
        let name: ErlAtom = "worker".parse().unwrap();
        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"normal").unwrap());
        for payload_variant in [false, true] {
            let (tx, rx) = local_inbox();
            let watcher = tx
                .identity_domain()
                .mint_pid(46, 0)
                .expect("valid local watcher")
                .to_erly();
            let ref_ = tx
                .identity_domain()
                .mint_ref([78, 0, 0])
                .expect("valid local monitor ref")
                .to_erly();
            let message = if payload_variant {
                DistMessage::PayloadMonitorPExit {
                    from: MonitorTarget::Name(name.clone()),
                    to: watcher,
                    ref_,
                    reason: reason.clone(),
                }
            } else {
                DistMessage::MonitorPExit {
                    from: MonitorTarget::Name(name.clone()),
                    to: watcher,
                    ref_,
                    reason: reason.clone(),
                }
            };
            assert!(collect_dist_events(&message, &at, &tx).unwrap());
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
        use dreamvm_resources::{DistEvent, DistMonitorRecipient};

        let at = atom_table();
        let target = make_erl_pid("remote@host");
        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"normal").unwrap());
        for payload_variant in [false, true] {
            let (tx, rx) = local_inbox();
            let watcher = tx
                .identity_domain()
                .mint_pid(47, 0)
                .expect("valid local watcher");
            let canonical_ref = tx
                .identity_domain()
                .mint_ref([80, 0, 0])
                .expect("valid local monitor reference");
            let message = if payload_variant {
                DistMessage::PayloadMonitorPExit {
                    from: MonitorTarget::Pid(target.clone()),
                    to: watcher.to_erly(),
                    ref_: canonical_ref.to_erly(),
                    reason: reason.clone(),
                }
            } else {
                DistMessage::MonitorPExit {
                    from: MonitorTarget::Pid(target.clone()),
                    to: watcher.to_erly(),
                    ref_: canonical_ref.to_erly(),
                    reason: reason.clone(),
                }
            };
            assert!(
                collect_dist_events_for_recipient(
                    &message,
                    &at,
                    &tx,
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

    // -----------------------------------------------------------------------
    // GROUP_LEADER tests
    // -----------------------------------------------------------------------

    /// `collect_dist_events` pushes `DistEvent::SetGroupLeader` for a
    /// `DOP_GROUP_LEADER` message.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn collect_group_leader_pushes_set_group_leader_event() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let mut table = process_table(&at);
        let member = spawn_pid(&mut table);
        let leader = make_erl_pid("leader@host");

        let msg = DistMessage::GroupLeader {
            from: leader.clone(),
            to: member.to_erly(),
        };

        let (tx, rx) = dreamvm_resources::DistInbox::new_in_domain(table.identity_domain().clone());
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
        drop(tx);

        assert!(pushed, "GROUP_LEADER must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::SetGroupLeader { to, leader: l } => {
                assert_eq!(to.to_erly().id(), member.id(), "member pid preserved");
                assert_eq!(l.to_erly(), leader, "leader pid preserved");
            }
            other => panic!("expected DistEvent::SetGroupLeader; got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // Task #92: normalize_inbound_pid / stale-pid detection
    // -----------------------------------------------------------------------

    /// A `SEND` for a stale pid is silently dropped at collect time.
    ///
    /// The stale pid (creation=1) arrives on a VM whose current incarnation
    /// is creation=2.  The message must not be delivered -- if it were, it
    /// could reach a newly-spawned process that coincidentally recycled the
    /// same id+serial as the pre-restart process.
    #[test]
    fn collect_send_to_stale_pid_is_dropped() {
        let at = atom_table();
        let stale_pid = ErlPid::new(ErlAtom::known("restart@host"), 1, 0, 1);

        let msg = DistMessage::Send {
            to: stale_pid,
            message: EtfTerm::Integer(42),
            trace_token: None,
        };

        let (tx, rx) = distributed_inbox("restart@host", 2);
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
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
        let at = atom_table();
        let live_pid = ErlPid::new(ErlAtom::known("live@host"), 1, 0, 2);

        let msg = DistMessage::Send {
            to: live_pid.clone(),
            message: EtfTerm::Integer(77),
            trace_token: None,
        };

        let (tx, rx) = distributed_inbox("live@host", 2);
        let identity_domain = tx.identity_domain().clone();
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
        drop(tx);

        assert!(pushed, "SEND with matching creation must push a DistEvent");
        let events = rx.drain();
        assert_eq!(events.len(), 1, "one event expected");
        match &events[0] {
            dreamvm_resources::DistEvent::Send { to, .. } => {
                assert_eq!(to.local_parts(&identity_domain), Some((1, 0)));
                assert_eq!(to.to_erly().creation(), 2, "live wire identity projects");
            }
            other => panic!("expected DistEvent::Send; got {other:?}"),
        }
    }

    /// A `SPAWN_REQUEST` arg containing this VM's exact live wire pid decodes
    /// to an Internal wrapper in the receiving domain.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn collect_spawn_request_strips_nested_this_node_pid_creation() {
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
            options: Vec::new().into(),
            trace_token: None,
        };

        let (tx, rx) = distributed_inbox("n2@127.0.0.1", 7);
        let identity_domain = tx.identity_domain().clone();
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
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
                assert_eq!(p.local_parts(&identity_domain), Some((5, 0)));
                assert_eq!(p.to_erly().creation(), 7, "live wire identity projects");
            }
            other => panic!("expected DistEvent::SpawnRequest; got {other:?}"),
        }
    }

    /// A genuinely-REMOTE pid nested in a `SPAWN_REQUEST` arg list keeps its
    /// creation -- only exact-current THIS-NODE pids gain local authority; a
    /// foreign pid's creation is real dist identity and must never be rewritten.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn collect_spawn_request_preserves_remote_pid_creation() {
        let at = atom_table();
        let remote_from = ErlPid::new("n1@127.0.0.1".parse::<ErlAtom>().unwrap(), 3, 0, 9);

        // A pid owned by a DIFFERENT node, creation 9 -- foreign identity.
        let foreign_pid = ErlPid::new("n1@127.0.0.1".parse::<ErlAtom>().unwrap(), 8, 0, 9);
        let arg_list = EtfTerm::List {
            elements: vec![EtfTerm::Pid(foreign_pid)],
            tail: Box::new(EtfTerm::Nil),
        };

        let msg = DistMessage::SpawnRequest {
            request_id: make_peer_ref("n1@127.0.0.1", 2),
            from: remote_from.clone(),
            group_leader: remote_from,
            module: "m".parse::<ErlAtom>().unwrap(),
            function: "f".parse::<ErlAtom>().unwrap(),
            arity: 1,
            arg_list,
            options: Vec::new().into(),
            trace_token: None,
        };

        let (tx, rx) = local_inbox();
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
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
                    p.to_erly().creation(),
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
        let at = atom_table();
        let node = ErlAtom::known("restarted@host");
        let pre_restart = ErlPid::new(node.clone(), 1, 0, 1);
        let post_restart = ErlPid::new(node, 1, 0, 2);
        let (tx, rx) = distributed_inbox("restarted@host", 2);

        // Pre-restart: must be dropped.
        {
            let msg = DistMessage::Send {
                to: pre_restart,
                message: EtfTerm::Integer(99),
                trace_token: None,
            };
            let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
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
            let pushed = collect_dist_events(&msg, &at, &tx).unwrap();
            assert!(
                pushed,
                "post-restart pid (creation=2) must be accepted on a creation=2 VM"
            );
            let events = rx.drain();
            assert_eq!(events.len(), 1);
        }
    }

    // -----------------------------------------------------------------------
    // Exact-current bookkeeping (dist_links / dist_monitors inserts).
    //
    // The connection classifies LINK and MONITOR_P identities before
    // retaining them. These tests verify the creation scenarios that drive
    // that decision.
    //
    // OTP source: `dist.c DOP_LINK` treats a pid with a non-matching creation
    // as external and replies `noproc` rather than inserting into the link
    // table.  `external.c::dec_is_this_node` -- accepts when creation matches
    // `erts_this_node->creation`.
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // SPAWN_REQUEST with the link option from a REMOTE parent.
    //
    // BEAM-compat regression: both SPAWN_REQUEST adapters used to call
    // `try_spawn_link(remote_parent, ...)`, which requires the parent in the
    // standalone local table and returned `Ok(None)` for a remote pid, so a
    // `spawn_link(Node, M, F, A)` from a C BEAM peer never linked, and the two
    // adapters even disagreed on the error (router `badarg` vs sched
    // `system_limit`). The fix routes both through
    // standalone `ProcessTable::apply_dist_spawn_request` reference path and
    // the scheduler's resident operation.
    //
    // OTP: `erl_process.c::erl_create_process` creates the child + a DIST_PROC
    // link to the remote parent (~13061); the reply sets
    // `ERTS_DIST_SPAWN_FLAG_LINK` (`dist.h:185`, bit 0).
    // -----------------------------------------------------------------------

    /// A SPAWN_REQUEST WITH the link option from a remote parent must spawn the
    /// child, set the reply's link_setup flag (bit 0), and surface the
    /// `(child, remote_parent)` pair in `ApplyOutcome::spawn_links` so the
    /// caller records the dist-side reverse link.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn apply_spawn_request_with_link_from_remote_parent_links_and_flags() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

        let at = atom_table();
        let mut table = process_table(&at);

        // A remote requester (different node) -- never in the local table.
        let remote_parent = ErlPid::new("peer@host".parse().unwrap(), 99, 0, 0);
        let req_ref = DreamRef::external(make_erl_ref(7));

        let event = DistEvent::SpawnRequest {
            peer_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
            request_id: req_ref,
            from: DreamPid::external(remote_parent.clone()),
            group_leader: DreamPid::external(remote_parent.clone()),
            module: "erlang".to_owned(),
            function: "apply".to_owned(),
            arity: 0,
            args: off(dreamvm_term::Term::nil()),
            options: off(opts_list(&["link"])),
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
        let child_identity = table
            .identity_domain()
            .classify_pid(child.clone(), None)
            .expect("spawn reply child is exact-current local");
        let remote_parent_identity = DreamPid::external(remote_parent.clone());
        assert!(
            flags.link_setup,
            "reply flags bit 0 (ERTS_DIST_SPAWN_FLAG_LINK) must be set"
        );
        assert!(
            !flags.monitor_setup,
            "link-only request: monitor flag bit 1 must be clear"
        );

        // The child carries the remote parent in its local link set.
        let proc = table
            .get(&child_identity)
            .expect("child must be in the table");
        assert!(
            proc.rare_opt()
                .is_some_and(|r| r.links.contains(&remote_parent_identity)),
            "child's link set must contain the remote parent pid"
        );

        // The dist-side reverse link pair is surfaced for the caller to record
        // in `dist_links` (drives the reverse DOP_EXIT on the child's death).
        assert_eq!(
            outcome.spawn_links,
            vec![(child_identity, remote_parent.clone())],
            "spawn_links must carry (child, remote_parent) for dist_links insert"
        );
    }

    /// A SPAWN_REQUEST whose `Opts` fall outside the receiver's accepted set is
    /// answered with `badopt` and a ZERO flag word -- and nothing else: no
    /// child, no link or monitor pair for the connection to record, and above
    /// all no connection teardown.
    ///
    /// The last part is the whole point. OTP reaches `invalid_message` (which
    /// does kill the connection) only for structural faults; option grammar is
    /// not structure, and its `if (opts_error > 1) goto invalid_message` guard
    /// at `dist.c:2933` is dead code because `erts_parse_spawn_opts` never
    /// returns more than 1. DREAM used to have no `badopt` in the distribution
    /// path at all: an unknown option decoded to `SpawnOption::Other` and was
    /// silently discarded, so the peer got a child it had asked to be
    /// configured differently.
    ///
    /// OTP: `dist.c:2930-2977` (`dist_spawn_error:` ->
    /// `erts_dsig_send_spawn_reply(..., make_small(0), am_badopt, token)`).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn apply_spawn_request_with_a_rejected_option_replies_badopt_and_spawns_nothing() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

        let at = atom_table();
        let mut table = process_table(&at);
        let before = table.len();

        let remote_parent = ErlPid::new("peer@host".parse().unwrap(), 99, 0, 0);
        let req_ref = DreamRef::external(make_erl_ref(11));

        // `{reply, error_only}` is a perfectly good option at the INITIATOR and
        // is exactly what OTP's sender strips before the wire; a peer that sent
        // it anyway is asking for something the target cannot honour.
        let opts = dreamvm_term::Term::cons(
            dreamvm_term::Term::tuple(vec![
                dreamvm_term::Term::atom(erly_symbols::Atom::from_utf8(b"reply").unwrap()),
                dreamvm_term::Term::atom(erly_symbols::Atom::from_utf8(b"error_only").unwrap()),
            ]),
            dreamvm_term::Term::nil(),
        );

        let event = DistEvent::SpawnRequest {
            peer_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
            request_id: req_ref,
            from: DreamPid::external(remote_parent.clone()),
            group_leader: DreamPid::external(remote_parent.clone()),
            module: "erlang".to_owned(),
            function: "apply".to_owned(),
            arity: 0,
            args: off(dreamvm_term::Term::nil()),
            options: off(opts),
        };

        let outcome = apply_events_to_table(vec![event], &mut table, &at);

        assert_eq!(outcome.replies.len(), 1, "exactly one SPAWN_REPLY");
        match &outcome.replies[0] {
            DistMessage::SpawnReply { result, flags, .. } => {
                assert_eq!(
                    result,
                    &SpawnResult::Error(erly_symbols::Atom::from_utf8(b"badopt").unwrap()),
                    "a rejected option list answers the atom `badopt`"
                );
                assert_eq!(
                    flags.to_raw(),
                    0,
                    "the badopt reply carries a zero flag word"
                );
            }
            other => panic!("expected an Error SPAWN_REPLY, got {other:?}"),
        }
        assert_eq!(table.len(), before, "badopt must not create a child");
        assert!(outcome.spawn_links.is_empty(), "no link pair to record");
        assert!(
            outcome.spawn_monitors.is_empty(),
            "no monitor triple to record"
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn apply_spawn_request_with_monitor_from_remote_parent_monitors_and_flags() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

        let at = atom_table();
        let mut table = process_table(&at);

        let remote_watcher = ErlPid::new("peer@host".parse().unwrap(), 99, 0, 0);
        let req_ref = DreamRef::external(make_erl_ref(11));

        let event = DistEvent::SpawnRequest {
            peer_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
            request_id: req_ref.clone(),
            from: DreamPid::external(remote_watcher.clone()),
            group_leader: DreamPid::external(remote_watcher.clone()),
            module: "erlang".to_owned(),
            function: "apply".to_owned(),
            arity: 0,
            args: off(dreamvm_term::Term::nil()),
            options: off(opts_list(&["monitor"])),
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
        let child_identity = table
            .identity_domain()
            .classify_pid(child.clone(), None)
            .expect("spawn reply child is exact-current local");
        let remote_watcher_identity = DreamPid::external(remote_watcher.clone());
        assert!(
            flags.monitor_setup,
            "reply flags bit 1 (ERTS_DIST_SPAWN_FLAG_MONITOR) must be set"
        );
        assert!(!flags.link_setup, "monitor-only: link bit must be clear");

        // The child records the remote requester as a watcher keyed on the
        // spawn ref; the child's exit walk over monitors_in emits the DOWN.
        let proc = table
            .get(&child_identity)
            .expect("child must be in the table");
        assert_eq!(
            proc.rare_opt().and_then(|r| r.monitors_in.get(&req_ref)),
            Some(&remote_watcher_identity),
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
            vec![(req_ref.to_erly(), child_identity, remote_watcher.clone())],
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn apply_spawn_request_with_link_and_monitor_sets_both_flags() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

        let at = atom_table();
        let mut table = process_table(&at);

        let remote = ErlPid::new("peer@host".parse().unwrap(), 99, 0, 0);
        let req_ref = DreamRef::external(make_erl_ref(12));

        let event = DistEvent::SpawnRequest {
            peer_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
            request_id: req_ref.clone(),
            from: DreamPid::external(remote.clone()),
            group_leader: DreamPid::external(remote.clone()),
            module: "erlang".to_owned(),
            function: "apply".to_owned(),
            arity: 0,
            args: off(dreamvm_term::Term::nil()),
            options: off(opts_list(&["link", "monitor"])),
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
        let child_identity = table
            .identity_domain()
            .classify_pid(child.clone(), None)
            .expect("spawn reply child is exact-current local");
        let remote_identity = DreamPid::external(remote.clone());
        assert!(
            flags.link_setup && flags.monitor_setup,
            "both reply flag bits (LINK | MONITOR) must be set"
        );

        let proc = table.get(&child_identity).expect("child present");
        assert!(
            proc.rare_opt()
                .is_some_and(|r| r.links.contains(&remote_identity)),
            "child's link set must contain the remote parent"
        );
        assert_eq!(
            proc.rare_opt().and_then(|r| r.monitors_in.get(&req_ref)),
            Some(&remote_identity),
            "child's monitors_in must map the spawn ref to the remote watcher"
        );

        assert_eq!(
            outcome.spawn_links,
            vec![(child_identity.clone(), remote.clone())],
            "spawn_links must carry the (child, remote_parent) pair"
        );
        assert_eq!(
            outcome.spawn_monitors,
            vec![(req_ref.to_erly(), child_identity, remote.clone())],
            "spawn_monitors must carry the (spawn_ref, child, remote_watcher) triple"
        );
    }

    /// A SPAWN_REQUEST WITHOUT the link option spawns the child but leaves the
    /// flag clear and surfaces no `spawn_links` entry.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn apply_spawn_request_no_link_from_remote_parent_no_link_no_flag() {
        use dreamvm_resources::DistEvent;
        use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

        let at = atom_table();
        let mut table = process_table(&at);
        let remote_parent = ErlPid::new("peer@host".parse().unwrap(), 99, 0, 0);

        let event = DistEvent::SpawnRequest {
            peer_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
            request_id: DreamRef::external(make_erl_ref(8)),
            from: DreamPid::external(remote_parent.clone()),
            group_leader: DreamPid::external(remote_parent.clone()),
            module: "erlang".to_owned(),
            function: "apply".to_owned(),
            arity: 0,
            args: off(dreamvm_term::Term::nil()),
            options: off(dreamvm_term::Term::nil()),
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
        let child_identity = table
            .identity_domain()
            .classify_pid(child, None)
            .expect("spawn reply child is exact-current local");
        assert!(
            !flags.link_setup,
            "no-link request: flag bit 0 must be clear"
        );
        assert!(
            !flags.monitor_setup,
            "no-monitor request: flag bit 1 must be clear"
        );
        let proc = table.get(&child_identity).expect("child present");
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn spawn_reply_error_only_suppresses_the_success_message() {
        use dreamvm_process::DistSpawnReplyState;
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let mut table = process_table(&at);
        let initiator = spawn_pid(&mut table);
        let spawn_ref = table
            .identity_domain()
            .classify_ref(make_erl_ref(21), None)
            .expect("source-erased test ref belongs to this domain");

        // The BIF would have recorded: error_only -> no_smsg, default tag.
        table.record_dist_spawn_reply_state(
            &initiator,
            spawn_ref.clone(),
            DistSpawnReplyState {
                peer_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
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
            to: initiator.clone(),
            request_id: spawn_ref.clone(),
            ok: true,
            pid: DreamPid::external(child),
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn spawn_reply_custom_monitor_tag_is_recorded_for_the_down() {
        use dreamvm_process::DistSpawnReplyState;
        use dreamvm_resources::DistEvent;
        use dreamvm_term::Pid as DreamPid;

        let at = atom_table();
        let mut table = process_table(&at);
        let initiator = spawn_pid(&mut table);
        let spawn_ref = table
            .identity_domain()
            .classify_ref(make_erl_ref(22), None)
            .expect("source-erased test ref belongs to this domain");
        let mytag = dreamvm_term::Term::atom_indexed(at.intern("mytag").unwrap());

        table.record_dist_spawn_reply_state(
            &initiator,
            spawn_ref.clone(),
            DistSpawnReplyState {
                peer_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
                reply_tag: off(mytag.clone()),
                no_smsg: true, // error_only
                no_emsg: false,
                link: false,
                monitor: true,
                monitor_tag: Some(off(mytag.clone())),
            },
        );

        let child = ErlPid::new("peer@host".parse().unwrap(), 6, 0, 0);
        let child_identity = DreamPid::external(child);
        let event = DistEvent::SpawnReply {
            to: initiator.clone(),
            request_id: spawn_ref.clone(),
            ok: true,
            pid: child_identity.clone(),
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
            Some(&OutgoingMonitorTarget::Pid(child_identity)),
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn spawn_reply_cannot_add_unrequested_link_or_monitor() {
        use dreamvm_process::DistSpawnReplyState;
        use dreamvm_resources::DistEvent;
        use dreamvm_term::Pid as DreamPid;

        let at = atom_table();
        let mut table = process_table(&at);
        let initiator = spawn_pid(&mut table);
        let spawn_ref = table
            .identity_domain()
            .classify_ref(make_erl_ref(28), None)
            .expect("source-erased test ref belongs to this domain");
        table.record_dist_spawn_reply_state(
            &initiator,
            spawn_ref.clone(),
            DistSpawnReplyState {
                peer_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
                reply_tag: off(Term::atom_indexed(at.intern("spawn_reply").unwrap())),
                no_smsg: false,
                no_emsg: false,
                link: false,
                monitor: false,
                monitor_tag: None,
            },
        );

        let child = make_erl_pid("peer@host");
        let child_identity = DreamPid::external(child);
        let outcome = apply_events_to_table(
            vec![DistEvent::SpawnReply {
                to: initiator.clone(),
                request_id: spawn_ref.clone(),
                ok: true,
                pid: child_identity.clone(),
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
                .is_none_or(|rare| !rare.links.contains(&child_identity))
        );
        assert!(
            process
                .rare_opt()
                .is_none_or(|rare| !rare.monitors_out.contains_key(&spawn_ref))
        );
        assert!(outcome.spawn_reply_actions.is_empty());
    }

    /// A SPAWN_REPLY with no recorded pending state is stale and is dropped.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn spawn_reply_without_state_is_dropped() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let mut table = process_table(&at);
        let initiator = spawn_pid(&mut table);
        let spawn_ref = table
            .identity_domain()
            .classify_ref(make_erl_ref(23), None)
            .expect("source-erased test ref belongs to this domain");
        let child = ErlPid::new("peer@host".parse().unwrap(), 7, 0, 0);

        let event = DistEvent::SpawnReply {
            to: initiator.clone(),
            request_id: spawn_ref,
            ok: true,
            pid: DreamPid::external(child.clone()),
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
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let (tx, rx) = local_inbox();
        let to = tx
            .identity_domain()
            .mint_pid(48, 0)
            .expect("valid local requester")
            .to_erly();
        let child = make_erl_pid("peer@host");
        let request_id = tx
            .identity_domain()
            .mint_ref([24, 0, 0])
            .expect("valid local request ref")
            .to_erly();
        let message = DistMessage::SpawnReply {
            request_id,
            to,
            flags: SpawnReplyFlags::from_raw(3),
            result: SpawnResult::Spawned(child),
            trace_token: None,
        };
        assert!(collect_dist_events(&message, &at, &tx).unwrap());
        assert!(matches!(
            rx.drain().as_slice(),
            [DistEvent::SpawnReply {
                link: true,
                monitor: true,
                ..
            }]
        ));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn requester_exit_monitor_only_reply_queues_remote_demonitor() {
        use dreamvm_process::DistSpawnReplyState;

        let at = atom_table();
        let mut table = process_table(&at);
        let requester = spawn_pid(&mut table);
        let request_ref = table
            .identity_domain()
            .classify_ref(make_erl_ref(25), None)
            .expect("source-erased test ref belongs to this domain");
        let reply_tag = Term::atom_indexed(at.intern("spawn_reply").unwrap());
        table.record_dist_spawn_reply_state(
            &requester,
            request_ref.clone(),
            DistSpawnReplyState {
                peer_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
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
        let child_identity = DreamPid::external(child);
        let outcome = apply_events_to_table(
            vec![DistEvent::SpawnReply {
                to: requester.clone(),
                request_id: request_ref.clone(),
                ok: true,
                pid: child_identity.clone(),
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
                if entry.target == dreamvm_process::DistMonitorTarget::Pid(child_identity)
                    && entry.ref_ == request_ref
        ));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn abandoned_monitor_only_reply_queues_remote_demonitor() {
        let at = atom_table();
        let mut table = process_table(&at);
        let requester = spawn_pid(&mut table);
        let request_ref = table
            .identity_domain()
            .classify_ref(make_erl_ref(27), None)
            .expect("source-erased test ref belongs to this domain");
        table.record_dist_spawn_cleanup(
            requester.clone(),
            request_ref.clone(),
            dreamvm_process::DistSpawnCleanupState {
                peer_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
                link: false,
                monitor: true,
                abandoned: true,
                exit_reason: None,
            },
        );
        let child = make_erl_pid("peer@host");
        let child_identity = DreamPid::external(child);
        let outcome = apply_events_to_table(
            vec![DistEvent::SpawnReply {
                to: requester.clone(),
                request_id: request_ref.clone(),
                ok: true,
                pid: child_identity.clone(),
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
                if entry.target == dreamvm_process::DistMonitorTarget::Pid(child_identity)
                    && entry.ref_ == request_ref
        ));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn spawn_reply_link_before_nodedown_uses_process_owned_backstop() {
        use dreamvm_process::DistSpawnReplyState;

        let at = atom_table();
        let mut table = process_table(&at);
        let requester = spawn_pid(&mut table);
        let request_ref = table
            .identity_domain()
            .classify_ref(make_erl_ref(26), None)
            .expect("source-erased test ref belongs to this domain");
        table.record_dist_spawn_reply_state(
            &requester,
            request_ref.clone(),
            DistSpawnReplyState {
                peer_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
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
                    to: requester.clone(),
                    request_id: request_ref,
                    ok: true,
                    pid: DreamPid::external(child.clone()),
                    error_reason: String::new(),
                    link: true,
                    monitor: false,
                },
                DistEvent::NodeDown {
                    node: erly_symbols::NodeName::parse("peer@host").unwrap(),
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
            Signal::Exit { from, link_exit: true, .. } if from.to_erly() == child
        ));
    }

    /// `MONITOR_P` for a stale pid is forwarded to the apply path (not dropped)
    /// so the apply path can synthesise the correct `noproc` reply.
    ///
    /// Dropping at collect time would leave the remote watcher's `monitor/2`
    /// call hanging indefinitely, which is worse than `noproc`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn collect_monitor_p_stale_pid_is_forwarded_for_noproc() {
        use dreamvm_resources::DistEvent;

        let at = atom_table();
        let mut table = process_table(&at);
        let raw = spawn_pid(&mut table);

        // Stale pid: creation=1, VM is creation=2.
        let stale_target = ErlPid::new(raw.node_atom(), raw.id(), raw.serial(), 1);
        let watcher = make_erl_pid("watcher@host");
        let ref_ = make_erl_ref(42);

        let msg = DistMessage::MonitorP {
            from: watcher.clone(),
            to: MonitorTarget::Pid(stale_target.clone()),
            ref_: ref_.clone(),
        };

        let (tx, rx) = local_inbox();
        let identity_domain = tx.identity_domain().clone();
        let pushed = collect_dist_events(&msg, &at, &tx).unwrap(); // local_creation=2
        drop(tx);

        assert!(
            pushed,
            "MONITOR_P with stale pid must be forwarded (not dropped) so apply \
             can synthesise noproc"
        );
        let events = rx.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            DistEvent::MonitorP {
                to, ref_: r, by, ..
            } => {
                assert_eq!(
                    to.to_erly().creation(),
                    stale_target.creation(),
                    "stale MonitorP target must retain its exact wire incarnation"
                );
                assert!(to.local_parts(&identity_domain).is_none());
                assert_eq!(r.to_erly(), ref_, "monitor ref preserved");
                assert_eq!(by.to_erly(), watcher, "watcher preserved");
            }
            other => panic!("expected DistEvent::MonitorP; got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // ALTACT_SIG_SEND (op 37, OTP 28+) retained routing
    //
    // OTP 28+ peers advertise DFLAG_ALTACT_SIG and deliver alias-targeted
    // signals and priority messages via DOP_ALTACT_SIG_SEND (op 37) rather
    // than DOP_ALIAS_SEND (op 33). These tests verify the retained
    // collect/apply routing matrix.
    //
    // OTP reference: dist.h:182 (DOP_ALTACT_SIG_SEND = 37),
    // dist.h:69 (DFLAG_ALTACT_SIG = 0x20 << 32),
    // dist.c:1646 (encode), dist.c:2579 (decode).
    // -----------------------------------------------------------------------
}
