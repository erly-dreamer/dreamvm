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

use dreamvm_atom_table::AtomTableError;
use dreamvm_resources::{DistEvent, DistInboxSender, DistMonitorObject, DistMonitorRecipient};

use dreamvm_resources::{
    OwnedMessageEnvelope, SelectedEtfExitEnvelope, SelectedEtfExitReason, SelectedEtfSeqTraceToken,
    SelectedMessageFrom, StagedToken,
};
use dreamvm_term::{Pid as DreamPid, Ref as DreamRef, VmIdentityDomain};

#[cfg(test)]
use erly_erldist::SpawnReplyFlags;
use erly_erldist::{AltactTarget, SpawnOptList, SpawnOption, SpawnResult};
use erly_erldist_tokio::{DistMessage, MonitorTarget};
use erly_symbols::{NodeName, Pid as ErlPid, Ref as ErlRef};

use crate::error::DistError;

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

/// Compile one decoded payload into a recipe.
///
/// Distribution imposes no term-count or byte ceiling beyond the frame the
/// transport already admitted, as in OTP. A payload the receiver cannot
/// represent is a typed error for the carrying connection, never a message
/// consumed without delivery.
fn compile_selected_etf_recipe(
    source: &erly_etf::Term,
    atom_table: &Arc<AtomTable>,
    domain: &dreamvm_term::VmIdentityDomain,
) -> Result<dreamvm_etf::SelectedEtfTermBuildRecipe, DistError> {
    use dreamvm_atom_table::AtomTableError;
    use dreamvm_etf::{
        SelectedEtfTermBuildLimits, SelectedEtfTermBuildRecipe, SelectedEtfTermBuildRecipeFailure,
    };

    let recipe = match SelectedEtfTermBuildRecipe::from_structurally_validated(
        source,
        domain,
        SelectedEtfTermBuildLimits::unlimited(),
    ) {
        Ok(recipe) => recipe,
        Err(SelectedEtfTermBuildRecipeFailure::Allocation) => {
            return Err(DistError::InboundStorageCapacity);
        }
        Err(SelectedEtfTermBuildRecipeFailure::Capacity)
        | Err(SelectedEtfTermBuildRecipeFailure::LocalIdentity(_)) => {
            return Err(DistError::InboundTermUnbuildable);
        }
        Err(SelectedEtfTermBuildRecipeFailure::Identity(error)) => return Err(error.into()),
    };
    let admission = recipe.try_for_each_atom(|atom| atom_table.intern(atom.as_str()).map(|_| ()));
    match admission {
        Ok(()) => Ok(recipe),
        Err(AtomTableError::CapExceeded { .. })
        | Err(AtomTableError::ProcessCapacityExceeded { .. }) => Err(DistError::AtomCapExceeded),
        Err(AtomTableError::NameTooLong { .. }) => Err(DistError::UnsupportedTermShape {
            reason: "atom name rejected by the atom table",
        }),
    }
}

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
    let label = compile_selected_etf_recipe(&fields[1], atom_table, domain)?;
    let sender = match &fields[3] {
        erly_etf::Term::Pid(pid) => {
            match atom_table.intern(pid.node().as_str()) {
                Ok(_) => {}
                Err(AtomTableError::CapExceeded { .. })
                | Err(AtomTableError::ProcessCapacityExceeded { .. }) => {
                    return Err(DistError::AtomCapExceeded);
                }
                Err(_) => return Ok(None),
            }
            Some(dreamvm_resources::SeqTraceSender::Pid(
                domain.classify_pid(pid.clone(), None)?,
            ))
        }
        erly_etf::Term::Atom(node) => {
            match atom_table.intern(node.as_str()) {
                Ok(_) => {}
                Err(AtomTableError::CapExceeded { .. })
                | Err(AtomTableError::ProcessCapacityExceeded { .. }) => {
                    return Err(DistError::AtomCapExceeded);
                }
                Err(_) => return Ok(None),
            }
            Some(dreamvm_resources::SeqTraceSender::Node(node.clone()))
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
    compile_selected_etf_recipe(reason, atom_table, domain).map(SelectedEtfExitReason::abnormal)
}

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

fn compile_selected_message(
    payload: &erly_etf::Term,
    trace_token: Option<&erly_etf::Term>,
    atom_table: &Arc<AtomTable>,
    domain: &dreamvm_term::VmIdentityDomain,
    priority: bool,
    peer_node: &NodeName,
) -> Result<OwnedMessageEnvelope, DistError> {
    let token = decode_selected_trace_token(trace_token, atom_table, domain)?
        .map_or(StagedToken::Reset, StagedToken::InstallEtf);
    let payload = compile_selected_etf_recipe(payload, atom_table, domain)?;
    Ok(OwnedMessageEnvelope::from_etf_recipe(
        payload,
        token,
        priority,
        SelectedMessageFrom::Atom(peer_node.as_atom().clone()),
    ))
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
/// that need connection-level recording (i.e. `PeerConnection::route_events_to_inbox`)
/// perform that recording before calling this function.
///
/// # Noproc MONITOR_P
///
/// `collect_dist_events` pushes `DistEvent::MonitorP` without checking pid
/// liveness (no resident authority exists here), even for stale pids (see
/// above). `Scheduler::apply_dist_events` queues the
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
/// 2. **Apply** (`Scheduler::apply_dist_events`): the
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
/// peer tried to intern a new atom via an inbound frame. Returns
/// [`DistError::UnsupportedTermShape`] or [`DistError::InboundTermUnbuildable`]
/// for a frame the receiver cannot represent; the carrying
/// [`PeerConnection`](crate::PeerConnection) closes that connection. A stale
/// pid or an unregistered name is mapped to `Ok(false)` so routing of
/// subsequent messages in the batch is not aborted.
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
    match prepare_dist_event_for_recipient(
        msg,
        atom_table,
        inbox.identity_domain(),
        peer_node,
        monitor_route,
    )? {
        Some(event) => {
            inbox.push(event);
            Ok(true)
        }
        None => Ok(false),
    }
}

/// Prepare one exact inbound event before connection or inbox publication.
pub(crate) fn prepare_dist_event_for_recipient(
    msg: &DistMessage,
    atom_table: &Arc<AtomTable>,
    identity_domain: &VmIdentityDomain,
    peer_node: &erly_symbols::NodeName,
    monitor_route: Option<(DreamRef, DistMonitorRecipient)>,
) -> Result<Option<DistEvent>, DistError> {
    validate_peer_bound_control_source(msg, peer_node)?;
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
                return Ok(None); // stale pid: drop silently
            };

            {
                let message = compile_selected_message(
                    message,
                    trace_token.as_ref(),
                    atom_table,
                    identity_domain,
                    false,
                    peer_node,
                )?;
                Ok(Some(DistEvent::Send {
                    to: normalized_to,
                    message,
                }))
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
                return Ok(None); // stale pid: drop silently
            };

            {
                let message = compile_selected_message(
                    message,
                    trace_token.as_ref(),
                    atom_table,
                    identity_domain,
                    false,
                    peer_node,
                )?;
                Ok(Some(DistEvent::Send {
                    to: normalized_to,
                    message,
                }))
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
        // (`Scheduler::apply_dist_events`) performs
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
                return Ok(None);
            }
            trace_pg_payload(message, "REG_SEND", to_name.as_str(), 0);
            trace_global_payload(message, to_name.as_str());
            // Decode the trace token when the wire opcode was `DOP_REG_SEND_TT`
            // (op 16, `trace_token` is `Some`).  Mirrors the `DOP_SEND_TT` path.
            //
            // OTP reference: `dist.c case DOP_REG_SEND_TT` (op 16):
            // `token = tuple[5]`, then passed to `erts_queue_dist_message`.

            {
                let message = compile_selected_message(
                    message,
                    trace_token.as_ref(),
                    atom_table,
                    identity_domain,
                    false,
                    peer_node,
                )?;
                Ok(Some(DistEvent::RegSend {
                    to_name: to_name.as_str().to_owned(),
                    message,
                }))
            }
        }

        // -------------------------------------------------------------------
        // EXIT (link-propagated) -- DOP_EXIT (op 3) / DOP_EXIT_TT (op 13).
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
                return Ok(None); // stale pid: drop silently
            };

            {
                let envelope = compile_selected_exit_envelope(
                    reason,
                    trace_token.as_ref(),
                    atom_table,
                    identity_domain,
                )?;
                Ok(Some(DistEvent::Exit {
                    to: normalized_to,
                    from: DreamPid::external(from.clone()).retained_in(identity_domain)?,
                    envelope,
                    link_exit: true,
                }))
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
                return Ok(None); // stale pid: drop silently
            };

            {
                let envelope = compile_selected_exit_envelope(
                    reason,
                    trace_token.as_ref(),
                    atom_table,
                    identity_domain,
                )?;
                Ok(Some(DistEvent::Exit {
                    to: normalized_to,
                    from: DreamPid::external(from.clone()).retained_in(identity_domain)?,
                    envelope,
                    link_exit: false,
                }))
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
                return Ok(None); // stale pid: drop silently
            };

            {
                let envelope = compile_selected_exit_envelope(
                    reason,
                    trace_token.as_ref(),
                    atom_table,
                    identity_domain,
                )?;
                Ok(Some(DistEvent::Exit {
                    to: normalized_to,
                    from: DreamPid::external(from.clone()).retained_in(identity_domain)?,
                    envelope,
                    link_exit: true,
                }))
            }
        }

        DistMessage::PayloadExit2 {
            from,
            to,
            reason,
            trace_token,
        } => {
            let Some(normalized_to) = classify_local_pid(to.clone(), identity_domain)? else {
                return Ok(None); // stale pid: drop silently
            };

            {
                let envelope = compile_selected_exit_envelope(
                    reason,
                    trace_token.as_ref(),
                    atom_table,
                    identity_domain,
                )?;
                Ok(Some(DistEvent::Exit {
                    to: normalized_to,
                    from: DreamPid::external(from.clone()).retained_in(identity_domain)?,
                    envelope,
                    link_exit: false,
                }))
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
            Ok(Some(DistEvent::Link {
                to: normalized_to,
                from: DreamPid::external(from.clone()).retained_in(identity_domain)?,
            }))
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
                Ok(Some(DistEvent::MonitorP {
                    peer_node: peer_node.clone(),
                    to: admitted_to,
                    ref_: DreamRef::external(ref_.clone()).retained_in(identity_domain)?,
                    by: DreamPid::external(from.clone()).retained_in(identity_domain)?,
                }))
            }
            MonitorTarget::Name(name) => {
                // The collect path has no resident authority; pass the name
                // through as MonitorPName for the scheduler's drain.
                //
                // OTP: dist.c:2375-2378 -- `erts_whereis_name_to_id`
                // resolves the atom; if undefined or a port, the noproc
                // reply is sent immediately.
                Ok(Some(DistEvent::MonitorPName {
                    peer_node: peer_node.clone(),
                    name: name.as_str().to_owned(),
                    ref_: DreamRef::external(ref_.clone()).retained_in(identity_domain)?,
                    by: DreamPid::external(from.clone()).retained_in(identity_domain)?,
                }))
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
                        return Ok(None);
                    }
                    return Err(DistError::NonLocalControlIdentity {
                        kind: "demonitor target pid",
                        value: watched.to_string(),
                    });
                };
                Ok(Some(DistEvent::DemonitorP {
                    to: normalized_to,
                    // The peer minted this ref when it established MONITOR_P.
                    // Preserve that external provenance: visible equality with
                    // one of this VM's refs must never confer local authority.
                    ref_: DreamRef::external(ref_.clone()).retained_in(identity_domain)?,
                }))
            }
            MonitorTarget::Name(name) => {
                // The collect path has no resident authority; pass the name
                // through as DemonitorPName for the scheduler's drain to
                // resolve and remove.
                //
                // OTP: dist.c:2440-2456 -- `is_atom(watched)` looks up the
                // name-keyed monitor by ref and deletes it.
                Ok(Some(DistEvent::DemonitorPName {
                    peer_node: peer_node.clone(),
                    name: name.as_str().to_owned(),
                    // As above, this is the remote initiator's ref, not a
                    // locally minted ref bounced back by the peer.
                    ref_: DreamRef::external(ref_.clone()).retained_in(identity_domain)?,
                }))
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
                return Ok(None); // stale pid: watcher is on a previous incarnation, drop
            };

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
                Ok(Some(DistEvent::MonitorPExit {
                    recipient,
                    ref_: admitted_ref,
                    from,
                    reason,
                }))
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
                return Ok(None); // stale pid: watcher is on a previous incarnation, drop
            };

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
                Ok(Some(DistEvent::MonitorPExit {
                    recipient,
                    ref_: admitted_ref,
                    from,
                    reason,
                }))
            }
        }

        // -------------------------------------------------------------------
        // UNLINK_ID -- OTP-23 unlink protocol.
        // -------------------------------------------------------------------
        DistMessage::UnlinkId { id, from, to } => {
            let Some(normalized_to) = classify_local_pid(to.clone(), identity_domain)? else {
                return Ok(None); // stale pid: drop silently
            };
            Ok(Some(DistEvent::Unlink {
                to: normalized_to,
                from: DreamPid::external(from.clone()).retained_in(identity_domain)?,
                id: *id,
            }))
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
                return Ok(None); // stale pid: drop silently
            };
            Ok(Some(DistEvent::UnlinkAck {
                to: normalized_to,
                from: DreamPid::external(from.clone()).retained_in(identity_domain)?,
                id: *id,
            }))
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
                return Ok(None); // stale pid: drop silently
            };
            Ok(Some(DistEvent::SetGroupLeader {
                to: normalized_to,
                // The leader field is a semantic pid, not a declaration that
                // the identity belongs to the sending peer. OTP forwards a
                // process's group leader verbatim, so a remote request can
                // legitimately point back into this receiving VM.
                leader: identity_domain.classify_pid(from.clone(), None)?,
            }))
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

            {
                let message = compile_selected_message(
                    message,
                    trace_token.as_ref(),
                    atom_table,
                    identity_domain,
                    false,
                    peer_node,
                )?;
                Ok(Some(DistEvent::AliasSend { alias, message }))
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
            arg_list,
            options,
            arity: wire_arity,
            trace_token,
        } => {
            let request_id = admitted_external_ref(
                request_id.clone(),
                identity_domain,
                "SPAWN_REQUEST request id",
            )?;
            let from =
                admitted_external_pid(from.clone(), identity_domain, "SPAWN_REQUEST parent pid")?;
            let group_leader = identity_domain.classify_pid(group_leader.clone(), None)?;

            let trace = match decode_selected_trace_token(
                trace_token.as_ref(),
                atom_table,
                identity_domain,
            )? {
                Some(token) => {
                    // Borrow the original canonical option serializer. Typed
                    // child options intentionally do not preserve this graph.
                    let mut encoded = Vec::new();
                    options
                        .encode_term(&mut encoded)
                        .map_err(|_| DistError::InboundTermUnbuildable)?;
                    let (original, rest) = erly_etf::decode_term(&encoded).map_err(|_| {
                        DistError::UnsupportedTermShape {
                            reason: "canonical spawn option encoding was not decodable",
                        }
                    })?;
                    assert!(rest.is_empty(), "one original option term is encoded");
                    Some(dreamvm_resources::SelectedInboundDistSpawnTrace {
                        module: module.clone(),
                        function: function.clone(),
                        arity: *wire_arity,
                        options: Arc::new(compile_selected_etf_recipe(
                            &original,
                            atom_table,
                            identity_domain,
                        )?),
                        token,
                    })
                }
                None => None,
            };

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
                                return Ok(Some(DistEvent::SpawnRequest {
                                    peer_node: peer_node.clone(),
                                    request_id,
                                    from,
                                    group_leader,
                                    trace,
                                    request: SelectedInboundDistSpawnRequest::Reject(
                                        SelectedInboundDistSpawnRejection::BadOpt,
                                    ),
                                }));
                            }
                        };
                        // OTP's `erts_internal:dist_spawn_init/1` ignores the MFA
                        // arity and runs `erlang:apply(M, F, Args)` on the list as
                        // sent, so the argument count is the list length. An
                        // improper list would exit `badarg` in the child after the
                        // spawn reply; DREAM instead closes the carrying
                        // connection, which only a non-conforming peer can provoke.
                        //
                        // LIST_EXT tails may themselves be proper lists. The selected
                        // encoder emits one cons per segment, so count the entire
                        // spine without changing the original decoded source.
                        let mut remaining = arg_list;
                        let mut argument_count = 0usize;
                        let proper_arguments = loop {
                            match remaining {
                                erly_etf::Term::Nil => break true,
                                erly_etf::Term::List { elements, tail } => {
                                    let Some(count) = argument_count.checked_add(elements.len())
                                    else {
                                        break false;
                                    };
                                    argument_count = count;
                                    remaining = tail.as_ref();
                                }
                                _ => break false,
                            }
                        };
                        let arity = u32::try_from(argument_count)
                            .ok()
                            .filter(|_| proper_arguments)
                            .ok_or(DistError::UnsupportedTermShape {
                                reason: "SPAWN_REQUEST argument list is not a proper list",
                            })?;
                        let arguments = match compile_selected_etf_recipe(
                            arg_list,
                            atom_table,
                            identity_domain,
                        ) {
                            Ok(arguments) => Some(arguments),
                            Err(DistError::AtomCapExceeded | DistError::InboundTermUnbuildable) => {
                                None
                            }
                            Err(error) => return Err(error),
                        };
                        match arguments {
                            Some(arguments) => SelectedInboundDistSpawnRequest::Build {
                                module: module.clone(),
                                function: function.clone(),
                                arity,
                                arguments: Arc::new(arguments),
                                options,
                            },
                            None => system_limit(),
                        }
                    }
                };
                Ok(Some(DistEvent::SpawnRequest {
                    peer_node: peer_node.clone(),
                    request_id,
                    from,
                    group_leader,
                    request,
                    trace,
                }))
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
            trace_token,
        } => {
            let Some(normalized_to) = classify_local_pid(to.clone(), identity_domain)? else {
                return Ok(None); // stale pid: drop silently
            };
            let trace_token =
                decode_selected_trace_token(trace_token.as_ref(), atom_table, identity_domain)?;
            let link = flags.link_setup;
            let monitor = flags.monitor_setup;
            match result {
                SpawnResult::Spawned(pid) => {
                    let pid = admitted_external_pid(
                        pid.clone(),
                        identity_domain,
                        "SPAWN_REPLY child pid",
                    )?;
                    Ok(Some(DistEvent::SpawnReply {
                        to: normalized_to,
                        request_id: admitted_local_ref(request_id.clone(), identity_domain)?,
                        ok: true,
                        pid,
                        error_reason: String::new(),
                        link,
                        monitor,
                        trace_token,
                    }))
                }
                SpawnResult::Error(reason_atom) => {
                    // Use a zero pid as the error-case pid (not meaningful).
                    Ok(Some(DistEvent::SpawnReply {
                        to: normalized_to.clone(),
                        request_id: admitted_local_ref(request_id.clone(), identity_domain)?,
                        ok: false,
                        pid: normalized_to,
                        error_reason: reason_atom.as_str().to_owned(),
                        link: false,
                        monitor: false,
                        trace_token,
                    }))
                }
                // SpawnResult is #[non_exhaustive]; future variants are unknown.
                _ => Ok(None),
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
                        return Ok(None); // stale pid: drop silently
                    };
                    // AltactSigSend carries a token in `trace_token` when
                    // `ERTS_DOP_ALTACT_SIG_FLG_TOKEN` (0x02) is set. Decode it
                    // and forward in `DistEvent::Send::trace_token`.

                    {
                        let message = compile_selected_message(
                            payload,
                            altact_trace_token.as_ref(),
                            atom_table,
                            identity_domain,
                            *prio,
                            peer_node,
                        )?;
                        Ok(Some(DistEvent::Send {
                            to: normalized_to,
                            message,
                        }))
                    }
                }
                (false, AltactTarget::Name(name)) => {
                    // Name pre-filter: skip ETF decode for unknown names (same
                    // rationale as DOP_REG_SEND -- avoids atom interning from
                    // hostile payloads).
                    if atom_table.by_name(name.as_str()).is_none() {
                        return Ok(None);
                    }
                    // Forward the token when `ERTS_DOP_ALTACT_SIG_FLG_TOKEN` (0x02)
                    // was set -- same pattern as the `DOP_REG_SEND_TT` path above.

                    {
                        let message = compile_selected_message(
                            payload,
                            altact_trace_token.as_ref(),
                            atom_table,
                            identity_domain,
                            *prio,
                            peer_node,
                        )?;
                        Ok(Some(DistEvent::RegSend {
                            to_name: name.as_str().to_owned(),
                            message,
                        }))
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

                    {
                        let message = compile_selected_message(
                            payload,
                            altact_trace_token.as_ref(),
                            atom_table,
                            identity_domain,
                            *prio,
                            peer_node,
                        )?;
                        Ok(Some(DistEvent::AliasSend { alias, message }))
                    }
                }

                // ---- exit signals (is_exit = true) ------------------------
                // EXIT semantics: ALTACT_SIG_SEND exit is a direct exit/2
                // signal (not link-propagated), matching EXIT2 semantics.
                // OTP: dist.c:2628 -- `erts_proc_sig_send_dist_exit`.
                (true, AltactTarget::Pid(pid)) => {
                    let Some(normalized_to) = classify_local_pid(pid.clone(), identity_domain)?
                    else {
                        return Ok(None); // stale pid: drop silently
                    };
                    // OTP passes the op-37 token through to
                    // `erts_proc_sig_send_dist_exit` for every target form
                    // (`dist.c` `case DOP_ALTACT_SIG_SEND`), so a pid-targeted
                    // exit installs it exactly like `DOP_EXIT2_TT` does.

                    let envelope = compile_selected_exit_envelope(
                        payload,
                        altact_trace_token.as_ref(),
                        atom_table,
                        identity_domain,
                    )?;
                    Ok(Some(DistEvent::Exit {
                        to: normalized_to,
                        from: exit_from
                            .as_ref()
                            .expect("exit sender classified above")
                            .clone(),

                        envelope,
                        link_exit: false, // EXIT2 semantics: direct, not link-propagated
                    }))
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

                    let envelope = compile_selected_exit_envelope(
                        payload,
                        altact_trace_token.as_ref(),
                        atom_table,
                        identity_domain,
                    )?;
                    Ok(Some(DistEvent::RegExit {
                        name: name.as_str().to_owned(),
                        from: exit_from
                            .as_ref()
                            .expect("exit sender classified above")
                            .clone(),

                        envelope,
                    }))
                }
                // Alias-targeted exit: carry the alias ref through as
                // DistEvent::AliasExit; the scheduler drain resolves it in the
                // alias_table to the owning pid and pushes the exit (or no-op if
                // the alias is deregistered). EXIT2 semantics.
                //
                // OTP: dist.c:2649-2683 (ALIAS flag keeps `to` a ref; EXIT flag
                // -> erts_proc_sig_send_dist_exit resolves the alias owner).
                (true, AltactTarget::Alias(alias)) => {
                    let envelope = compile_selected_exit_envelope(
                        payload,
                        altact_trace_token.as_ref(),
                        atom_table,
                        identity_domain,
                    )?;
                    Ok(Some(DistEvent::AliasExit {
                        alias: admitted_local_ref(alias.clone(), identity_domain)?,
                        from: exit_from.expect("exit sender classified above"),

                        envelope,
                        priority: *prio,
                    }))
                }
                // Future AltactTarget variant (the enum is #[non_exhaustive]):
                // silently drop until DREAM learns to route it.
                _ => Ok(None),
            }
        }

        // All other variants are skipped (deferred or no-op at this version).
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use erly_erldist::AltactTarget;
    use erly_erldist_tokio::DistMessage;
    use erly_etf::Term as EtfTerm;
    use erly_symbols::{Atom as ErlAtom, Pid as ErlPid, Ref as ErlRef};

    fn atom_table() -> Arc<AtomTable> {
        Arc::new(AtomTable::default())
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
    /// The caller (`PeerConnection::route_events_to_inbox`) must close the connection on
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
            matches!(result, Err(crate::error::DistError::AtomCapExceeded)),
            "SEND with novel atom to a full atom table must return AtomCapExceeded, got: {result:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Exact-classification boundary in apply_events_to_table
    // -----------------------------------------------------------------------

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

    #[test]
    fn collect_spawn_request_counts_segmented_proper_arguments() {
        use dreamvm_resources::{DistEvent, SelectedInboundDistSpawnRequest};

        let at = atom_table();
        let (tx, rx) = local_inbox();
        let arguments = erly_etf::Term::List {
            elements: vec![erly_etf::Term::Tuple(vec![erly_etf::Term::SmallInteger(1)])],
            tail: Box::new(erly_etf::Term::List {
                elements: vec![erly_etf::Term::SmallInteger(2)],
                tail: Box::new(erly_etf::Term::Nil),
            }),
        };
        let mut message = DistMessage::SpawnRequest {
            request_id: make_peer_ref("peer@host", 31),
            from: make_erl_pid("peer@host"),
            group_leader: make_erl_pid("peer@host"),
            module: "erlang".parse().unwrap(),
            function: "display".parse().unwrap(),
            arity: 2,
            arg_list: arguments,
            options: SpawnOptList::proper(Vec::new()),
            trace_token: None,
        };
        assert!(collect_dist_events(&message, &at, &tx).unwrap());
        assert!(matches!(
            rx.drain().as_slice(),
            [DistEvent::SpawnRequest {
                request: SelectedInboundDistSpawnRequest::Build { arity: 2, .. },
                ..
            }]
        ));
        let DistMessage::SpawnRequest { arity, .. } = &mut message else {
            unreachable!()
        };
        // OTP applies the argument list as sent and ignores the MFA arity.
        *arity = 1;
        assert!(collect_dist_events(&message, &at, &tx).unwrap());
        assert!(matches!(
            rx.drain().as_slice(),
            [DistEvent::SpawnRequest {
                request: SelectedInboundDistSpawnRequest::Build { arity: 2, .. },
                ..
            }]
        ));
        let DistMessage::SpawnRequest {
            arity, arg_list, ..
        } = &mut message
        else {
            unreachable!()
        };
        *arity = 2;
        let erly_etf::Term::List { tail, .. } = arg_list else {
            unreachable!()
        };
        **tail = erly_etf::Term::SmallInteger(2);
        assert!(matches!(
            collect_dist_events(&message, &at, &tx),
            Err(DistError::UnsupportedTermShape { .. })
        ));
        assert!(rx.drain().is_empty(), "rejected arguments never publish");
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
