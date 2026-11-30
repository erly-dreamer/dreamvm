//! Reconstructs a deterministic `.sim.cbor` [`SimCounterexampleArtifact`] fixture from a
//! crash-frozen [`CrashDump`] incident bundle (`FlightRing` + mailbox heads + `CausalToken` +
//! `StateLineage`), optionally shrinking the schedule via Zeller's `ddmin` (`dreamvm debug export`).

#![forbid(unsafe_code)]

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_word::{ATOM_ERROR, ATOM_OK, RawWord};
use erly_crashdump::cbor::{CrashDump, IncidentEntry};
use erly_crashdump::sim_reproducer::{
    SIM_REPRODUCER_SCHEMA_VERSION, SimCounterexampleArtifact, SimFaultEntry,
};

use crate::provenance::digest_str_fnv1a;
use crate::sim_cluster_multi::{
    MAX_SIM_NODES, MultiNodeSimCluster, SimFailureKind, SimProbeFailure, erlang_text,
    shrink_sim_counterexample,
};

fn parse_mfa(mfa: &str) -> Option<(&str, &str, u8)> {
    let base = mfa.split(" (").next().unwrap_or(mfa).trim();
    let (mf, arity) = base.rsplit_once('/')?;
    let (m, f) = mf.split_once(':')?;
    if m.is_empty() || f.is_empty() {
        return None;
    }
    Some((m, f, arity.parse().ok()?))
}

fn infer_entry_mfa<'a>(
    dump: &'a CrashDump,
    inc: Option<&'a IncidentEntry>,
) -> Option<(&'a str, &'a str, u8)> {
    if let Some(i) = inc {
        if let Some(proc_info) = dump.processes.iter().find(|p| p.pid == i.crashed_pid) {
            if let Some(ref sp) = proc_info.spawned_as
                && let Some(mfa) = parse_mfa(sp)
            {
                return Some(mfa);
            }
            if let Some(ref cf) = proc_info.current_function
                && let Some(mfa) = parse_mfa(cf)
            {
                return Some(mfa);
            }
        }
        for frame in i.stitched_stack.iter().rev() {
            if !frame.starts_with('[')
                && !frame.starts_with('{')
                && let Some(mfa) = parse_mfa(frame)
            {
                return Some(mfa);
            }
        }
        return None;
    }
    for p in &dump.processes {
        if let Some(ref sp) = p.spawned_as
            && let Some(mfa) = parse_mfa(sp)
            && mfa.0 != "erlang"
        {
            return Some(mfa);
        }
    }
    None
}

fn synthesize_faults(reason: &str, nodes: &[String]) -> Vec<SimFaultEntry> {
    let mut faults = Vec::new();
    if nodes.len() >= 2 {
        if reason.contains("partition") || reason.contains("noconnection") {
            faults.push(SimFaultEntry {
                step: 1,
                kind: "asymmetric_partition".to_owned(),
                node_a: nodes[0].clone(),
                node_b: nodes[1].clone(),
                param: 0,
                detail: String::new(),
            });
        }
        if let Some(fk) = ["enospc", "eio"]
            .into_iter()
            .find(|kind| reason.contains(kind))
        {
            faults.push(SimFaultEntry {
                step: 1,
                kind: "fs_fault".to_owned(),
                node_a: nodes[0].clone(),
                node_b: "/sim/data".to_owned(),
                param: 0,
                detail: fk.to_owned(),
            });
        }
    }
    faults
}

/// Reconstructs a deterministic `.sim.cbor` [`SimCounterexampleArtifact`] from `dump` (selecting
/// `incident_id` or the latest incident). Supply BEAM code that reproduces the selected
/// incident from an inferred or explicit zero-arity entry. When `shrink` is true, the
/// exporter minimizes the reproduced schedule via `ddmin`.
pub fn reconstruct_sim_scenario_from_incident(
    dump: &CrashDump,
    incident_id: Option<u64>,
    beam_blobs: &[Vec<u8>],
    override_mfa: Option<(&str, &str)>,
    shrink: bool,
) -> Result<SimCounterexampleArtifact, String> {
    let inc = match incident_id {
        Some(target_id) => {
            let found = dump
                .incidents
                .iter()
                .find(|i| i.incident_id == target_id)
                .ok_or_else(|| format!("incident #{target_id} not found in snapshot"))?;
            Some(found)
        }
        None => dump.incidents.last(),
    };

    let (mod_name, fun_name) = match override_mfa {
        Some(entry) => entry,
        None => {
            let (m, f, arity) = infer_entry_mfa(dump, inc).ok_or_else(|| {
                "could not infer a replay entry; supply a zero-arity entry".to_owned()
            })?;
            if arity != 0 {
                return Err(format!(
                    "replay entry {m}:{f}/{arity} requires arguments; supply a zero-arity entry"
                ));
            }
            (m, f)
        }
    };
    let scenario = format!("{mod_name}:{fun_name}");

    let mut nodes: Vec<String> = Vec::new();
    if let Some(ref ni) = dump.node {
        if !ni.name.is_empty() && ni.name != "nonode@nohost" {
            nodes.push(ni.name.clone());
        }
        for peer in &ni.peers {
            if !peer.name.is_empty() && !nodes.contains(&peer.name) {
                nodes.push(peer.name.clone());
            }
        }
    }
    if nodes.is_empty() {
        nodes.push("node_a@sim".to_owned());
    }
    if nodes.len() > MAX_SIM_NODES {
        return Err(format!(
            "replay node count {} exceeds the simulator limit of {MAX_SIM_NODES}",
            nodes.len()
        ));
    }
    let schedulers_per_node = dump.schedulers.len().clamp(1, 16);
    let seed_basis = match inc {
        Some(i) => format!(
            "{}:{}:{}:{}",
            scenario, i.incident_id, i.fingerprint, i.crashed_pid
        ),
        None => format!("{scenario}:{}", dump.slogan),
    };
    let master_seed = digest_str_fnv1a(&seed_basis);
    let initial_faults = synthesize_faults(inc.map_or(&dump.slogan, |i| &i.exit_reason), &nodes);

    let mut reconstructed_steps: Vec<String> = Vec::new();
    if let Some(i) = inc {
        for ann in &i.annotations {
            match ann.principal.as_str() {
                "dreamvm:senders_verdict" => {
                    reconstructed_steps.push(format!("senders_verdict: {}", ann.summary));
                }
                "dreamvm:causal_context" => {
                    reconstructed_steps.push(format!("causal_origin: {}", ann.summary));
                    for hop in ann.proposed_next_steps.iter().take(8) {
                        reconstructed_steps.push(format!("causal_hop: {hop}"));
                    }
                }
                "dreamvm:state_lineage" => {
                    reconstructed_steps.push(format!("lineage: {}", ann.summary));
                    for tr in ann.proposed_next_steps.iter().take(8) {
                        reconstructed_steps.push(format!("state_transition: {tr}"));
                    }
                }
                "dreamvm:mailbox_heads" => {
                    for mh in ann.proposed_next_steps.iter().take(4) {
                        reconstructed_steps.push(format!("mailbox_head: {mh}"));
                    }
                }
                _ => {}
            }
        }
        for fev in i.events.iter().take(12) {
            reconstructed_steps.push(format!(
                "flight[seq={} sched={}]: {} {}",
                fev.seq, fev.sched_id, fev.kind, fev.actor_pid
            ));
        }
    } else {
        for fev in dump.flight_ring.iter().take(12) {
            reconstructed_steps.push(format!(
                "flight[seq={} sched={}]: {} {}",
                fev.seq, fev.sched_id, fev.kind, fev.actor_pid
            ));
        }
    }

    let node_refs: Vec<&str> = nodes.iter().map(String::as_str).collect();
    let mut setup_error = None;
    let mut run_probe = |cand_faults: &[SimFaultEntry],
                         cand_max_turns: usize,
                         cand_burst: usize|
     -> Option<SimProbeFailure> {
        let mut cluster = MultiNodeSimCluster::new(&node_refs, schedulers_per_node, master_seed);
        cluster.set_burst_turns(cand_burst);
        cluster.set_scheduled_faults(cand_faults.to_vec());
        for blob in beam_blobs {
            if let Err(error) = cluster.load_beam_on_all_nodes(blob) {
                setup_error = Some(format!("could not load replay code: {error}"));
                return None;
            }
        }
        let ma = cluster.nodes[0].atoms.intern(mod_name);
        let fa = cluster.nodes[0].atoms.intern(fun_name);
        if cluster.nodes[0]
            .code_server
            .resolve_export(ma, fa, 0)
            .is_none()
        {
            setup_error = Some(format!(
                "replay entry {scenario}/0 is missing from the supplied BEAM code"
            ));
            return None;
        }
        let pid = cluster.nodes[0].spawn_beam_mfa(mod_name, fun_name, &[]);
        let summary = cluster.run_until_quiescent(1_000, cand_max_turns);
        if let Some(expected) = inc {
            // The fingerprint identifies the reason class and stack spine across runs.
            // Full reasons can contain run-specific values such as PIDs or references.
            let matching = cluster.nodes.iter().find_map(|node| {
                node.dir.incidents.recent().into_iter().find(|observed| {
                    if expected.fingerprint == 0 {
                        observed.exit_reason == expected.exit_reason
                    } else {
                        observed.fingerprint == expected.fingerprint
                    }
                })
            })?;
            return Some(SimProbeFailure {
                kind: SimFailureKind::Incident {
                    fingerprint: matching.fingerprint,
                },
                failure_reason: format!("incident:{}", matching.exit_reason),
                summary,
            });
        }
        if let Some(rec) = cluster.nodes[0].completed_record(pid) {
            if let Some((class, reason)) = &rec.uncaught_exception {
                return Some(SimProbeFailure {
                    kind: SimFailureKind::uncaught(
                        *class,
                        reason,
                        &rec.exit_reason,
                        &cluster.nodes[0].atoms,
                    ),
                    failure_reason: format!(
                        "uncaught_exception:{}",
                        erlang_text(&rec.exit_reason, &cluster.nodes[0].atoms)
                    ),
                    summary,
                });
            }
            if let Some(ref ret) = rec.normal_return
                && !matches!(ret, DetachedTerm::Immediate(w) if *w == RawWord::atom(ATOM_OK))
            {
                let mut tmp = dreamvm_core_heap::RegionOwner::with_capacity(16, 2);
                let rw = ret.materialize_into(&mut tmp);
                let is_err = tmp
                    .with_turn_read(rw, |read, bw| {
                        read.tuple_arity(bw).is_some_and(|a| a >= 1)
                            && read.tuple_element_1based(bw, 1).and_then(|e| e.as_atom())
                                == Some(ATOM_ERROR)
                    })
                    .unwrap_or(false);
                if is_err {
                    return Some(SimProbeFailure {
                        kind: SimFailureKind::invariant(ret, &cluster.nodes[0].atoms),
                        failure_reason: format!(
                            "invariant_failed:{}",
                            erlang_text(ret, &cluster.nodes[0].atoms)
                        ),
                        summary,
                    });
                }
            }
        }
        for sim in &cluster.nodes {
            if let Some(last_inc) = sim.dir.incidents.recent().last() {
                return Some(SimProbeFailure {
                    kind: SimFailureKind::Incident {
                        fingerprint: last_inc.fingerprint,
                    },
                    failure_reason: format!("incident:{}", last_inc.exit_reason),
                    summary,
                });
            }
        }
        None
    };

    let max_turns = 2_000usize;
    if shrink {
        if let Some(mut minimized) = shrink_sim_counterexample(
            &scenario,
            master_seed,
            &node_refs,
            schedulers_per_node,
            1_000,
            max_turns,
            &initial_faults,
            run_probe,
        ) {
            for step in reconstructed_steps {
                if minimized.causal_steps.len() < 48 {
                    minimized.causal_steps.push(step);
                }
            }
            return Ok(minimized);
        }
    } else if let Some(probe_fail) = run_probe(&initial_faults, max_turns, 1) {
        let mut steps = probe_fail.summary.causal_steps;
        for s in reconstructed_steps {
            if steps.len() < 48 {
                steps.push(s);
            }
        }
        return Ok(SimCounterexampleArtifact {
            schema_version: SIM_REPRODUCER_SCHEMA_VERSION,
            scenario,
            master_seed,
            nodes,
            schedulers_per_node,
            reduction_budget: 1_000,
            max_turns,
            burst_turns: 1,
            original_fault_count: initial_faults.len(),
            faults: initial_faults,
            failure_reason: probe_fail.failure_reason,
            trace_digest: probe_fail.summary.trace_digest,
            schedule_switches: probe_fail.summary.schedule_switches,
            virtual_ms: probe_fail.summary.virtual_ms,
            causal_steps: steps,
        });
    }
    if let Some(error) = setup_error {
        return Err(error);
    }
    let target = inc.map_or_else(
        || "a failure".to_owned(),
        |i| format!("incident #{}", i.incident_id),
    );
    Err(format!(
        "{scenario} did not reproduce {target} within {max_turns} turns"
    ))
}
