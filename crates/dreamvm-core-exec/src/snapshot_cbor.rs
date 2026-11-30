//! Live VM snapshot builder producing the unified [`erly_crashdump::cbor::CrashDump`] CBOR
//! model shared across `dreamvm:snapshot/1`, `dreamvm inspect crashdump query`, and `dreamvm mcp`.

use dreamvm_core_actor::{
    FlightEvent, NativeKind, NativePending, PROC_FLAG_SUSPENDED, PROC_FLAG_WAITING,
    PidSlotDirectory,
};
use dreamvm_core_code::CodeServer;
use dreamvm_core_word::{AtomTable, RawWord};
use erly_crashdump::cbor::{
    CrashDump, FlightEventEntry, FlightRingCoverage, IncidentAnnotationEntry, IncidentEntry,
    MemoryStats, ModuleInfo, NativeActorEntry, NodeInfo, ProcessInfo, SchedulerInfo,
    ShadowStackEntry, SnapshotPreface, SnapshotTier, TruncationMarker, WaitProfileEntry,
    write_crashdump,
};

/// Options controlling `dreamvm:snapshot/1` and live crashdump population.
#[derive(Clone, Debug)]
pub struct SnapshotOptions {
    pub slogan: String,
    pub created: String,
    pub system_version: String,
    /// How the snapshot was collected: `"live"` samples a VM on real time
    /// while it runs, so sections taken moments apart may disagree;
    /// `"sim_deterministic"` samples a VM on simulated time.
    pub collection_mode: String,
    pub tier: SnapshotTier,
    pub sections: Vec<String>,
    pub max_procs: usize,
    pub max_flight_events: usize,
    /// Encoded-size budget enforced by [`encode_snapshot_cbor`] and
    /// [`encode_live_snapshot_cbor`]; [`capture_live_crashdump`] does not
    /// read it.
    pub max_bytes: usize,
    pub now_ns: u64,
    pub incident_id: Option<u64>,
}

impl Default for SnapshotOptions {
    fn default() -> Self {
        Self {
            slogan: "live_snapshot".to_string(),
            created: "0".to_string(),
            system_version: format!("DREAM {} [dream-vm] [64-bit]", env!("CARGO_PKG_VERSION")),
            collection_mode: "live".to_string(),
            tier: SnapshotTier::Full,
            sections: Vec::new(),
            max_procs: 4_096,
            max_flight_events: 2_048,
            max_bytes: 16 * 1024 * 1024,
            now_ns: 0,
            incident_id: None,
        }
    }
}

/// Formats a `RawWord` local PID as `<0.Number.Serial>`, the numbers `pid_to_list/1` shows.
#[must_use]
pub fn format_pid_for_dump(pid: RawWord) -> String {
    if let Some((number, serial)) = pid.local_pid_numbers() {
        format!("<0.{number}.{serial}>")
    } else {
        format!("0x{:x}", pid.0)
    }
}

fn format_flight_event(ev: FlightEvent) -> FlightEventEntry {
    FlightEventEntry {
        seq: ev.seq,
        sched_id: ev.sched_id,
        kind: ev.kind.as_str().to_string(),
        deschedule_reason: ev.deschedule_reason().as_str().to_string(),
        actor_pid: format_pid_for_dump(ev.actor_pid),
        peer_or_aux: ev.peer_or_aux,
        reductions: ev.reductions,
        home_tag: ev.home_tag_raw(),
    }
}

fn unpack_cur_mfa_string(packed: u64, atoms: &AtomTable) -> Option<String> {
    if packed == 0 {
        return None;
    }
    let is_neg_one = (packed & (1u64 << 62)) != 0;
    let m = ((packed >> 24) & 0xFF_FFFF) as u32;
    let f = (packed & 0xFF_FFFF) as u32;
    let m_str = atoms.resolve(m)?;
    let f_str = atoms.resolve(f)?;
    if is_neg_one {
        // OTP text parser requires non-negative u8 arity in `M:F/A`; represent native `-1`
        // as `/0` in the OTP-compatible `ProcessInfo` string while `native_actors` carries full detail.
        Some(format!("{m_str}:{f_str}/0"))
    } else {
        let arity = ((packed >> 48) & 0xFF) as u8;
        Some(format!("{m_str}:{f_str}/{arity}"))
    }
}

/// Captures a live [`CrashDump`] from the runtime directory, code server, and atom table.
///
/// Capture does not pause the VM: each section is sampled in turn, so
/// sections can disagree about state that changed in between.
#[must_use]
pub fn capture_live_crashdump(
    dir: &PidSlotDirectory,
    code_server: Option<&CodeServer>,
    atoms: &AtomTable,
    opts: &SnapshotOptions,
) -> CrashDump {
    let mut dump = CrashDump::new(&opts.slogan, &opts.created, &opts.system_version);
    let wants = |sec: &str| -> bool {
        opts.sections.is_empty() || opts.sections.iter().any(|s| s == sec || s == "all")
    };

    let mut truncations: Vec<TruncationMarker> = Vec::new();

    // Atom count & table (omitted in Summary tier to stay compact).
    let want_atom_names = opts.tier == SnapshotTier::Full && wants("atoms");
    let (atom_count, atom_names) = atoms.with_read_slice(|slice| {
        let names: Vec<String> = if want_atom_names {
            slice
                .iter()
                .skip(1)
                .map(std::string::ToString::to_string)
                .collect()
        } else {
            Vec::new()
        };
        (slice.len().saturating_sub(1), names)
    });
    dump.atom_count = Some(atom_count as u64);
    dump.atoms = atom_names;

    // Node identity.
    let local_node_atom = dir.local_node_atom();
    if local_node_atom != 0
        && let Some(node_name) = atoms.resolve(local_node_atom)
        && node_name != "nonode@nohost"
    {
        dump.node = Some(NodeInfo {
            name: node_name,
            creation: None,
            peers: Vec::new(),
        });
    }

    // Schedulers.
    if wants("schedulers") {
        let online = dir.online_schedulers();
        for (idx, shard) in dir.shards.iter().take(online).enumerate() {
            dump.schedulers.push(SchedulerInfo {
                id: (idx + 1) as u32,
                current_process: None,
                run_queue_len: Some(shard.stats.run_queue_length()),
                reductions: Some(shard.stats.reductions()),
                turns: Some(shard.stats.turns()),
            });
        }
    }

    // Processes + Wait Profiles + Memory sum. A capped capture takes native
    // processes first, so their `native_actors` entries keep a process row.
    let natives = dir.native_processes();
    let mut all_pids = dir.all_live_pids();
    all_pids.sort_by_key(|pid| !natives.iter().any(|np| np.pid == *pid));
    let total_live = all_pids.len();
    dump.process_count = Some(total_live as u64);
    let proc_cap = match opts.tier {
        SnapshotTier::Summary => opts.max_procs.min(64),
        SnapshotTier::Section | SnapshotTier::Full => opts.max_procs,
    };
    let mut total_proc_bytes: u64 = 0;

    if wants("processes") || wants("wait_profiles") || wants("memory") {
        for (idx, pid) in all_pids.iter().copied().enumerate() {
            let Some(slot) = dir.slot_for_pid(pid) else {
                continue;
            };
            let heap_words = slot
                .total_heap_words
                .load(std::sync::atomic::Ordering::Acquire);
            total_proc_bytes = total_proc_bytes.saturating_add(heap_words.saturating_mul(8));

            if idx >= proc_cap {
                continue;
            }

            let pid_str = format_pid_for_dump(pid);
            if wants("processes") {
                let reg_name = dir.registered_name_of(pid).and_then(|a| atoms.resolve(a));
                let bits = slot
                    .proc_flags_bits
                    .load(std::sync::atomic::Ordering::Acquire);
                let state = if (bits & PROC_FLAG_SUSPENDED) != 0 {
                    "Suspended"
                } else if (bits & PROC_FLAG_WAITING) != 0 {
                    "Waiting"
                } else {
                    "Scheduled"
                };
                let spawned_as = slot.initial_call().and_then(|(m, f, a)| {
                    Some(format!("{}:{}/{a}", atoms.resolve(m)?, atoms.resolve(f)?))
                });
                let current_function = unpack_cur_mfa_string(
                    slot.cur_mfa_packed
                        .load(std::sync::atomic::Ordering::Acquire),
                    atoms,
                );
                let qlen = u64::from(
                    slot.msg_queue_len
                        .load(std::sync::atomic::Ordering::Acquire)
                        .saturating_add(slot.pending_signal_len()),
                );
                dump.processes.push(ProcessInfo {
                    pid: pid_str.clone(),
                    registered_name: reg_name,
                    state: state.to_string(),
                    spawned_as,
                    current_function,
                    reductions: None,
                    stack_heap_words: Some(heap_words),
                    message_queue_len: Some(qlen),
                });
            }

            if wants("wait_profiles") && opts.tier != SnapshotTier::Summary {
                let wp = slot.wait_profile_snapshot(opts.now_ns);
                dump.wait_profiles.push(WaitProfileEntry {
                    pid: pid_str,
                    executing_ns: wp.executing_ns,
                    run_queue_wait_ns: wp.run_queue_wait_ns,
                    receive_wait_ns: wp.receive_wait_ns,
                    trap_offload_wait_ns: wp.trap_offload_wait_ns,
                });
            }
        }

        let emits_wait_profiles = wants("wait_profiles") && opts.tier != SnapshotTier::Summary;
        if total_live > proc_cap && (wants("processes") || emits_wait_profiles) {
            truncations.push(TruncationMarker {
                reason: "max_procs".to_string(),
                omitted_bytes: ((total_live - proc_cap) * 128) as u64,
            });
        }
    }

    // Native Rust actors.
    if wants("native_actors") {
        for np in natives {
            let pid_str = format_pid_for_dump(np.pid);
            let type_name = np
                .type_name
                .and_then(|a| atoms.resolve(a))
                .unwrap_or_else(|| match np.kind {
                    NativeKind::RustHome | NativeKind::RustFuture => "async".to_string(),
                    NativeKind::RustService => "gen_server".to_string(),
                    NativeKind::RustFiber => "fiber".to_string(),
                    NativeKind::RustThread => "thread".to_string(),
                });
            let home = match np.kind {
                NativeKind::RustHome | NativeKind::RustFuture => "async",
                NativeKind::RustService => "service",
                NativeKind::RustFiber => "fiber",
                NativeKind::RustThread => "thread",
            };
            let suspend_point = match np.pending {
                NativePending::None => "none",
                NativePending::Trap => "beam_reentry",
                NativePending::Await => "await_mailbox",
            };
            let rust_bytes = dreamvm_alloc::origin_live_bytes(np.origin_slot) as u64;
            dump.native_actors.push(NativeActorEntry {
                pid: pid_str,
                type_name,
                home: home.to_string(),
                vm_heap_bytes: np.vm_heap_bytes,
                rust_heap_bytes: rust_bytes,
                suspend_point: suspend_point.to_string(),
                held_resources: Vec::new(),
                inspected_state: None,
                panic_backtrace: None,
            });
        }
    }

    // Loaded modules & code memory.
    let mut total_code_bytes: u64 = 0;
    if let Some(cs) = code_server
        && (wants("modules") || wants("memory"))
    {
        for mod_atom in cs.modules_with_code() {
            let cur_bytes = cs
                .get_active(mod_atom)
                .map_or(0, |m| m.insns.len().saturating_mul(8));
            let old_bytes = cs
                .get_old(mod_atom)
                .map(|m| m.insns.len().saturating_mul(8));
            total_code_bytes = total_code_bytes
                .saturating_add(cur_bytes as u64)
                .saturating_add(old_bytes.unwrap_or(0) as u64);
            if wants("modules")
                && opts.tier != SnapshotTier::Summary
                && let Some(name) = atoms.resolve(mod_atom)
            {
                dump.modules.push(ModuleInfo {
                    name,
                    current_size_bytes: Some(cur_bytes as u64),
                    old_size_bytes: old_bytes.map(|b| b as u64),
                });
            }
        }
    }

    if wants("memory") {
        dump.memory = Some(MemoryStats {
            total: None,
            processes: Some(total_proc_bytes),
            processes_used: Some(total_proc_bytes),
            system: None,
            atom: None,
            atom_used: None,
            binary: None,
            code: if code_server.is_some() {
                Some(total_code_bytes)
            } else {
                None
            },
            ets: None,
        });
    }

    // FlightRing coverage + coherent events across active scheduler rings.
    let mut coverage = Vec::new();
    let mut merged_events: Vec<FlightEvent> = Vec::new();
    let mut omitted_events = 0usize;
    let online = dir.online_schedulers();
    for (sched_idx, ring) in dir.shard_flight_rings.iter().take(online).enumerate() {
        let (written, first_ts, last_ts) = ring.coverage_bounds();
        if written > 0 || sched_idx == 0 {
            coverage.push(FlightRingCoverage {
                sched_id: sched_idx as u16,
                capacity: ring.capacity() as u64,
                written_events: written,
                first_ts_ns: first_ts,
                last_ts_ns: last_ts,
            });
        }
        if wants("flight_ring") && opts.tier != SnapshotTier::Summary && written > 0 {
            let mut events = ring.snapshot();
            if events.len() > opts.max_flight_events {
                let excess = events.len() - opts.max_flight_events;
                events.drain(0..excess);
                omitted_events += excess;
            }
            merged_events.extend(events);
        }
    }
    if !merged_events.is_empty() {
        merged_events.sort_by_key(|e| (e.seq, e.sched_id));
        if merged_events.len() > opts.max_flight_events {
            let excess = merged_events.len() - opts.max_flight_events;
            merged_events.drain(0..excess);
            omitted_events += excess;
        }
        dump.flight_ring = merged_events.into_iter().map(format_flight_event).collect();
    }
    if omitted_events > 0 {
        truncations.push(TruncationMarker {
            reason: "max_flight_events".to_string(),
            omitted_bytes: (omitted_events * core::mem::size_of::<FlightEvent>()) as u64,
        });
    }

    // Crash-frozen incidents; shadow stacks are read from the same records, so either
    // section selects the walk.
    let want_incidents = wants("incidents");
    if want_incidents || wants("shadow_stacks") {
        for rec in dir.incidents.recent() {
            if let Some(filter_id) = opts.incident_id
                && rec.id.0 != filter_id
            {
                continue;
            }
            let pid_str = format_pid_for_dump(rec.crashed_pid);
            let shadow_strs: Vec<String> = rec
                .shadow_frames
                .iter()
                .map(|sf| {
                    let loc = match (&sf.file, sf.line) {
                        (Some(f), l) if l > 0 => format!(" ({f}:{l})"),
                        _ => String::new(),
                    };
                    if sf.repeats > 1 {
                        format!("{} x{}{loc}", sf.mfa, sf.repeats)
                    } else {
                        format!("{}{loc}", sf.mfa)
                    }
                })
                .collect();
            if !shadow_strs.is_empty() && wants("shadow_stacks") {
                dump.shadow_stacks.push(ShadowStackEntry {
                    pid: pid_str.clone(),
                    frames: shadow_strs.clone(),
                    elided_gap: rec.shadow_dropped,
                });
            }
            if !want_incidents {
                continue;
            }
            let mut annotations: Vec<IncidentAnnotationEntry> = rec
                .annotations
                .iter()
                .map(|a| IncidentAnnotationEntry {
                    principal: a.principal.clone(),
                    summary: a.summary.clone(),
                    proposed_next_steps: a.proposed_next_steps.clone(),
                    timestamp_ns: a.timestamp_ns,
                })
                .collect();
            let recent_senders_vec: Vec<String> = if !rec.recent_senders.is_empty() {
                rec.recent_senders
                    .into_iter()
                    .map(format_pid_for_dump)
                    .collect()
            } else {
                Vec::new()
            };
            annotations.push(IncidentAnnotationEntry {
                principal: "dreamvm:senders_verdict".to_string(),
                summary: rec.recent_senders_status.verdict_label(),
                proposed_next_steps: Vec::new(),
                timestamp_ns: rec.timestamp_ns,
            });
            if let Some(ctok) = rec.causal_token {
                let ingress = rec
                    .causal_ingress
                    .clone()
                    .unwrap_or_else(|| format!("tag:{}", ctok.ingress_tag));
                let hop_lines: Vec<String> = rec
                    .causal_hops
                    .iter()
                    .map(|h| {
                        format!(
                            "hop {} -> {} -> {} ({})",
                            h.serial,
                            format_pid_for_dump(h.from_pid),
                            format_pid_for_dump(h.to_pid),
                            h.note
                        )
                    })
                    .collect();
                annotations.push(IncidentAnnotationEntry {
                    principal: "dreamvm:causal_context".to_string(),
                    summary: format!(
                        "context_id=0x{:016x} serial={} ingress={} origin={}",
                        ctok.context_id,
                        ctok.serial,
                        ingress,
                        format_pid_for_dump(ctok.origin_pid)
                    ),
                    proposed_next_steps: hop_lines,
                    timestamp_ns: ctok.origin_ts_ns,
                });
            }
            if !rec.state_lineage.is_empty() {
                let steps: Vec<String> = rec
                    .state_lineage
                    .iter()
                    .map(|e| {
                        format!(
                            "sender={} msg_hash=0x{:016x} 0x{:016x}->0x{:016x} @{}ns",
                            format_pid_for_dump(e.sender_pid),
                            e.msg_summary_hash,
                            e.pre_state_digest,
                            e.post_state_digest,
                            e.ts_ns
                        )
                    })
                    .collect();
                annotations.push(IncidentAnnotationEntry {
                    principal: "dreamvm:state_lineage".to_string(),
                    summary: format!("{} state-mutating transition(s)", steps.len()),
                    proposed_next_steps: steps,
                    timestamp_ns: rec.timestamp_ns,
                });
            }
            if !rec.mailbox_heads.is_empty() {
                annotations.push(IncidentAnnotationEntry {
                    principal: "dreamvm:mailbox_heads".to_string(),
                    summary: format!("{} unread mailbox head(s)", rec.mailbox_heads.len()),
                    proposed_next_steps: rec.mailbox_heads.clone(),
                    timestamp_ns: rec.timestamp_ns,
                });
            }
            dump.incidents.push(IncidentEntry {
                incident_id: rec.id.0,
                timestamp_ns: rec.timestamp_ns,
                crashed_pid: pid_str.clone(),
                sched_id: rec.sched_id,
                exit_reason: rec.exit_reason,
                recent_senders: recent_senders_vec,
                events: rec
                    .actor_events
                    .into_iter()
                    .map(format_flight_event)
                    .collect(),
                wait_profile: Some(WaitProfileEntry {
                    pid: pid_str,
                    executing_ns: rec.wait_profile.executing_ns,
                    run_queue_wait_ns: rec.wait_profile.run_queue_wait_ns,
                    receive_wait_ns: rec.wait_profile.receive_wait_ns,
                    trap_offload_wait_ns: rec.wait_profile.trap_offload_wait_ns,
                }),
                native_backtrace: rec.native_backtrace,
                inspected_state: rec.inspected_state,
                fingerprint: rec.fingerprint,
                occurrence: rec.occurrence,
                stitched_stack: rec.stitched_stack,
                shadow_frames: shadow_strs,
                shadow_dropped: rec.shadow_dropped,
                annotations,
            });
        }
    }

    let truncated_items = truncations.len() as u64;
    let omitted_bytes: u64 = truncations.iter().map(|t| t.omitted_bytes).sum();
    dump.truncations = truncations;
    dump.preface = Some(SnapshotPreface {
        collection_mode: opts.collection_mode.clone(),
        tier: opts.tier.as_str().to_string(),
        incident_id: opts.incident_id,
        flight_ring_coverage: coverage,
        truncated_items,
        omitted_bytes,
    });

    dump
}

/// Encodes [`capture_live_crashdump`] to CBOR bytes no longer than `opts.max_bytes`.
///
/// An oversized `Section` or `Full` snapshot falls back to a `Summary`-tier snapshot carrying an
/// explicit `max_bytes` [`TruncationMarker`]; see [`encode_snapshot_cbor`].
///
/// # Errors
///
/// Returns a message when encoding fails or when even the summary exceeds `opts.max_bytes`.
pub fn encode_live_snapshot_cbor(
    dir: &PidSlotDirectory,
    code_server: Option<&CodeServer>,
    atoms: &AtomTable,
    opts: &SnapshotOptions,
) -> Result<Vec<u8>, String> {
    let capture = |opts: &SnapshotOptions| capture_live_crashdump(dir, code_server, atoms, opts);
    encode_snapshot_cbor(capture(opts), opts, capture).map(|(buf, _)| buf)
}

/// Encodes `dump`, captured with `opts`, to CBOR bytes no longer than `opts.max_bytes`.
///
/// When `dump` is too large and is not already a `Summary`, `summary` captures the dump again
/// with the options it is given (a copy of `opts` at the `Summary` tier), and that dump is
/// encoded instead with an explicit `max_bytes` [`TruncationMarker`] counting the bytes the
/// first encoding was over. Returns the bytes with the dump they encode.
///
/// # Errors
///
/// Returns a message when encoding fails or when even the summary exceeds `opts.max_bytes`.
pub fn encode_snapshot_cbor(
    mut dump: CrashDump,
    opts: &SnapshotOptions,
    summary: impl FnOnce(&SnapshotOptions) -> CrashDump,
) -> Result<(Vec<u8>, CrashDump), String> {
    let mut buf = Vec::with_capacity(4096);
    write_crashdump(&dump, &mut buf)?;
    if buf.len() > opts.max_bytes && opts.tier != SnapshotTier::Summary {
        let omitted = (buf.len() - opts.max_bytes) as u64;
        let mut fallback_opts = opts.clone();
        fallback_opts.tier = SnapshotTier::Summary;
        dump = summary(&fallback_opts);
        let marker = TruncationMarker {
            reason: "max_bytes".to_string(),
            omitted_bytes: omitted,
        };
        dump.truncations.push(marker);
        if let Some(pref) = dump.preface.as_mut() {
            pref.truncated_items += 1;
            pref.omitted_bytes += omitted;
        }
        buf.clear();
        write_crashdump(&dump, &mut buf)?;
    }
    if buf.len() > opts.max_bytes {
        return Err(format!(
            "summary snapshot needs {} bytes, more than max_bytes {}",
            buf.len(),
            opts.max_bytes
        ));
    }
    Ok((buf, dump))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_encoded_snapshot_fits_max_bytes() {
        let atoms = AtomTable::with_bootstrap();
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let encode = |tier, max_bytes| {
            let opts = SnapshotOptions {
                tier,
                max_bytes,
                ..SnapshotOptions::default()
            };
            encode_live_snapshot_cbor(&dir, None, &atoms, &opts)
        };
        let full = encode(SnapshotTier::Full, usize::MAX).unwrap().len();
        for tier in [
            SnapshotTier::Summary,
            SnapshotTier::Section,
            SnapshotTier::Full,
        ] {
            for max_bytes in (1..=full).step_by(full.div_ceil(256)) {
                if let Ok(buf) = encode(tier, max_bytes) {
                    assert!(buf.len() <= max_bytes, "{tier:?} at {max_bytes}");
                }
            }
            assert!(encode(tier, 1).is_err(), "{tier:?}");
            assert!(encode(tier, full).is_ok(), "{tier:?}");
        }
    }

    /// Data attached after capture counts against the budget: the final model
    /// is what must fit, and the summary carries the truncation receipt.
    #[test]
    fn attached_data_counts_against_the_byte_budget() {
        let atoms = AtomTable::with_bootstrap();
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let capture = |opts: &SnapshotOptions| {
            let mut dump = capture_live_crashdump(&dir, None, &atoms, opts);
            if opts.tier == SnapshotTier::Full {
                dump.recent_log = vec![
                    erly_crashdump::cbor::LogEntry {
                        level: "error".to_string(),
                        message: "x".repeat(4096),
                        meta: Vec::new(),
                    };
                    64
                ];
            }
            dump
        };
        let captured = capture_live_crashdump(&dir, None, &atoms, &SnapshotOptions::default());
        let mut bare = Vec::new();
        write_crashdump(&captured, &mut bare).unwrap();
        let opts = SnapshotOptions {
            max_bytes: bare.len() + 1024,
            ..SnapshotOptions::default()
        };

        let (buf, dump) = encode_snapshot_cbor(capture(&opts), &opts, capture).unwrap();
        assert!(buf.len() <= opts.max_bytes);
        assert!(
            dump.recent_log.is_empty(),
            "the summary replaced the full dump"
        );
        let marker = dump.truncations.last().expect("truncation receipt");
        assert_eq!(marker.reason, "max_bytes");
        assert!(marker.omitted_bytes > 0);
        let preface = dump.preface.as_ref().expect("preface");
        assert_eq!(preface.tier, "summary");
        assert_eq!(preface.truncated_items, dump.truncations.len() as u64);
    }
}
