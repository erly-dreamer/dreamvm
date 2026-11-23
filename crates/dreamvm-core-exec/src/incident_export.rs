//! Reconstructs a deterministic `.sim.cbor` [`SimCounterexampleArtifact`] fixture from a
//! crash-frozen [`CrashDump`] incident bundle (`FlightRing` + mailbox heads + `CausalToken` +
//! `StateLineage`), optionally shrinking the schedule via Zeller's `ddmin` (`dreamvm incident export`).

#![forbid(unsafe_code)]

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_word::{ATOM_ERROR, ATOM_OK, RawWord};
use dreamvm_logging::crashdump::{CrashDump, IncidentEntry};
use dreamvm_logging::sim_reproducer::{
    SIM_REPRODUCER_SCHEMA_VERSION, SimCounterexampleArtifact, SimFaultEntry,
};

use crate::provenance::digest_str_fnv1a;
use crate::sim_cluster_multi::{MultiNodeSimCluster, SimProbeFailure, shrink_sim_counterexample};

fn strip_arity(mfa: &str) -> Option<(String, String)> {
    let base = mfa.split(" (").next().unwrap_or(mfa).trim();
    let without_arity = base.rsplit_once('/').map_or(base, |(mf, _)| mf);
    let (m, f) = without_arity.split_once(':')?;
    if m.is_empty() || f.is_empty() {
        return None;
    }
    Some((m.to_owned(), f.to_owned()))
}

fn infer_entry_mfa(dump: &CrashDump, inc: Option<&IncidentEntry>) -> (String, String) {
    if let Some(i) = inc {
        if let Some(proc_info) = dump.processes.iter().find(|p| p.pid == i.crashed_pid) {
            if let Some(ref sp) = proc_info.spawned_as
                && let Some(mf) = strip_arity(sp)
            {
                return mf;
            }
            if let Some(ref cf) = proc_info.current_function
                && let Some(mf) = strip_arity(cf)
            {
                return mf;
            }
        }
        for frame in i.stitched_stack.iter().rev() {
            if !frame.starts_with('[')
                && !frame.starts_with('{')
                && let Some(mf) = strip_arity(frame)
            {
                return mf;
            }
        }
    }
    for p in &dump.processes {
        if let Some(ref sp) = p.spawned_as
            && let Some(mf) = strip_arity(sp)
            && mf.0 != "erlang"
        {
            return mf;
        }
    }
    ("incident_repro".to_owned(), "sim_entry".to_owned())
}

fn synthesize_faults_from_dump(dump: &CrashDump, nodes: &[String]) -> Vec<SimFaultEntry> {
    let mut faults = Vec::new();
    if nodes.len() >= 2 {
        // Check if any annotation or slogan mentions partition / noconnection / enospc / eio:
        let mut mentions_partition =
            dump.slogan.contains("partition") || dump.slogan.contains("noconnection");
        let mut fs_kind: Option<&str> = None;
        for inc in &dump.incidents {
            if inc.exit_reason.contains("noconnection") || inc.exit_reason.contains("partition") {
                mentions_partition = true;
            }
            if inc.exit_reason.contains("enospc") {
                fs_kind = Some("enospc");
            } else if inc.exit_reason.contains("eio") {
                fs_kind = Some("eio");
            }
        }
        if mentions_partition {
            faults.push(SimFaultEntry {
                step: 1,
                kind: "asymmetric_partition".to_owned(),
                node_a: nodes[0].clone(),
                node_b: nodes[1].clone(),
                param: 0,
                detail: String::new(),
            });
        }
        if let Some(fk) = fs_kind {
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
/// `incident_id` or the latest incident) and shrinks the schedule via `ddmin` when `beam_blobs`
/// are supplied and `shrink == true`.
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
        Some((m, f)) => (m.to_owned(), f.to_owned()),
        None => infer_entry_mfa(dump, inc),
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

    let schedulers_per_node = dump.schedulers.len().clamp(1, 16);
    let seed_basis = match inc {
        Some(i) => format!(
            "{}:{}:{}:{}",
            scenario, i.incident_id, i.fingerprint, i.crashed_pid
        ),
        None => format!("{scenario}:{}", dump.slogan),
    };
    let master_seed = digest_str_fnv1a(&seed_basis);
    let initial_faults = synthesize_faults_from_dump(dump, &nodes);

    let mut reconstructed_steps: Vec<String> = Vec::new();
    let mut base_reason = dump.slogan.clone();
    if let Some(i) = inc {
        base_reason = format!("incident #{}: {}", i.incident_id, i.exit_reason);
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

    // When `.beam` code is available, verify and optionally `ddmin`-minimize the live reproduction!
    if !beam_blobs.is_empty() {
        let node_refs: Vec<&str> = nodes.iter().map(String::as_str).collect();
        let run_probe = |cand_faults: &[SimFaultEntry],
                         cand_max_turns: usize,
                         cand_burst: usize|
         -> Option<SimProbeFailure> {
            let mut cluster =
                MultiNodeSimCluster::new(&node_refs, schedulers_per_node, master_seed);
            cluster.set_burst_turns(cand_burst);
            cluster.set_scheduled_faults(cand_faults.to_vec());
            for blob in beam_blobs {
                if cluster.load_beam_on_all_nodes(blob).is_err() {
                    return None;
                }
            }
            let ma = cluster.nodes[0].atoms.intern(&mod_name);
            let fa = cluster.nodes[0].atoms.intern(&fun_name);
            if cluster.nodes[0]
                .code_server
                .resolve_export(ma, fa, 0)
                .is_none()
            {
                return None;
            }
            let pid = cluster.nodes[0].spawn_beam_mfa(&mod_name, &fun_name, &[]);
            let summary = cluster.run_until_quiescent(1_000, cand_max_turns);
            if let Some(rec) = cluster.nodes[0].completed_record(pid) {
                if rec.uncaught_exception.is_some() {
                    return Some(SimProbeFailure {
                        failure_reason: format!("uncaught_exception:{:?}", rec.exit_reason),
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
                            failure_reason: format!("invariant_failed:{ret:?}"),
                            summary,
                        });
                    }
                }
            }
            for sim in &cluster.nodes {
                if let Some(last_inc) = sim.dir.incidents.recent().last() {
                    return Some(SimProbeFailure {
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
                max_turns: probe_fail.summary.turns.max(1),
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
    }

    Ok(SimCounterexampleArtifact {
        schema_version: SIM_REPRODUCER_SCHEMA_VERSION,
        scenario,
        master_seed,
        nodes,
        schedulers_per_node,
        reduction_budget: 1_000,
        max_turns: 2_000,
        burst_turns: 1,
        original_fault_count: initial_faults.len(),
        faults: initial_faults,
        failure_reason: base_reason,
        trace_digest: inc.map_or(master_seed, |i| i.fingerprint),
        schedule_switches: 0,
        virtual_ms: inc.map_or(0, |i| i.timestamp_ns / 1_000_000),
        causal_steps: reconstructed_steps,
    })
}
