//! `dreamvm mcp`: 4-Surface Model Context Protocol (MCP) server over `--stdio` and
//! loopback `127.0.0.1` TCP for AI-assisted and operator triage.
//!
//! Exposes all four agent-operability surfaces over JSON-RPC 2.0:
//! 1. **Surface 1 (`dreamvm_verb_manifest`):** Typed verb registry carrying `capability`
//!    (`read_only | mutating | requires_grant`), `runtime_cost`
//!    (`o1 | bounded_scan | heavy_slack_gated | stop_the_world`), and `payload_class`
//!    (`scalar | summary_card | paged_section | stream_artifact`).
//! 2. **Surface 2 (`tools/call` shared Rust verbs & `next_verbs` hints):** Invokes the
//!    same Rust handlers as `dreamvm inspect crashdump query`, `dreamvm debug`, and `SimCluster`
//!    counterfactual verification, stamping agent annotations with `{agent, session_id, client_id}`.
//! 3. **Surface 3 (`dreamvm://session/summary` / `dreamvm_session_summary`):** Compaction-resilient
//!    session card (`<= 2 KiB`) tracking `sections_already_read`, `pinned_findings`, active
//!    grants, and planned shadow-recording counts across context compactions.
//! 4. **Surface 4 (`dreamvm_incident_info` / `dreamvm_snapshot_query`):** Bounded
//!    `summary | section | full` evidence queries keeping end-to-end incident triage `<= 7` calls
//!    and `<= 32 KiB` cumulative payload.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::Args;
use dreamvm_core_actor::{DetachedTerm, FreezeScope};
use dreamvm_core_code::{CodeServer, beam_loader};
use dreamvm_core_exec::SimCluster;
use dreamvm_core_word::{AtomTable, RawWord, SMALL_MAX, SMALL_MIN};
use dreamvm_host_runtime::logging::crashdump::{
    CrashDump, SnapshotTier, query_crashdump_value, read_crashdump, write_crashdump,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::debug_cmd::{verb_arm_shadow_plan, verb_freeze_plan};

/// CLI arguments for `dreamvm mcp`.
#[derive(Args, Debug)]
pub(crate) struct McpArgs {
    /// Speak JSON-RPC 2.0 over stdin/stdout (default when `--listen` is omitted).
    #[arg(long)]
    pub stdio: bool,
    /// Bind a loopback TCP socket (`127.0.0.1:PORT`). Non-loopback addresses are refused
    /// unless `--allow-remote` is explicitly passed.
    #[arg(long, value_name = "ADDR")]
    pub listen: Option<SocketAddr>,
    /// Explicitly permit binding to a non-loopback address.
    #[arg(long)]
    pub allow_remote: bool,
    /// Optional CBOR crashdump or `dreamvm:snapshot/1` file loaded as the evidence store.
    #[arg(long, value_name = "FILE")]
    pub dump: Option<PathBuf>,
    /// Optional directory or `.beam` paths available to `dreamvm_sim_check` counterfactual runs.
    #[arg(long = "pa", value_name = "PATH")]
    pub beam_paths: Vec<PathBuf>,
    /// Grant `mutating` capability verbs (`arm_shadow`, `freeze`, `thaw`). Defaults to `false` (read-only).
    #[arg(long)]
    pub allow_mutating: bool,
    /// Grant `+D` dev-mode privileges (`requires_grant`, e.g., `node` freeze scope).
    #[arg(long)]
    pub dev_mode: bool,
    /// Session identifier stamped onto incident annotations (`{agent, session_id, client_id}`).
    #[arg(long, default_value = "mcp-session-1")]
    pub session_id: String,
}

/// Capability tier of an MCP verb (`Surface 1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum VerbCapability {
    ReadOnly,
    Mutating,
    RequiresGrant,
}

/// Runtime observer-cost class of an MCP verb (`Surface 1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum VerbRuntimeCost {
    O1,
    BoundedScan,
    HeavySlackGated,
    StopTheWorld,
}

/// Payload size class of an MCP verb (`Surface 1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum VerbPayloadClass {
    Scalar,
    SummaryCard,
    PagedSection,
    StreamArtifact,
}

/// Metadata descriptor for one shared DREAM MCP verb.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct VerbDescriptor {
    pub name: &'static str,
    pub description: &'static str,
    pub capability: VerbCapability,
    pub runtime_cost: VerbRuntimeCost,
    pub payload_class: VerbPayloadClass,
}

const VERB_MANIFEST: &[VerbDescriptor] = &[
    VerbDescriptor {
        name: "dreamvm_verb_manifest",
        description: "List all DREAM MCP verbs with capability, runtime_cost, and payload_class metadata.",
        capability: VerbCapability::ReadOnly,
        runtime_cost: VerbRuntimeCost::O1,
        payload_class: VerbPayloadClass::SummaryCard,
    },
    VerbDescriptor {
        name: "dreamvm_incident_info",
        description: "Query a crash-frozen IncidentId by tier (summary | section | full) and section (summary | recent_senders | flight_ring | shadow_ring | stitched_stack | wait_profile | annotations).",
        capability: VerbCapability::ReadOnly,
        runtime_cost: VerbRuntimeCost::O1,
        payload_class: VerbPayloadClass::PagedSection,
    },
    VerbDescriptor {
        name: "dreamvm_snapshot_query",
        description: "Query unified CBOR snapshot/crashdump evidence at summary (<= 4 KiB), section, or full tier.",
        capability: VerbCapability::ReadOnly,
        runtime_cost: VerbRuntimeCost::BoundedScan,
        payload_class: VerbPayloadClass::PagedSection,
    },
    VerbDescriptor {
        name: "dreamvm_session_summary",
        description: "Read the compaction-resilient <= 2 KiB session summary (sections_already_read, pinned_findings, grants).",
        capability: VerbCapability::ReadOnly,
        runtime_cost: VerbRuntimeCost::O1,
        payload_class: VerbPayloadClass::SummaryCard,
    },
    VerbDescriptor {
        name: "dreamvm_sim_check",
        description: "Run a deterministic single-thread SimCluster counterfactual replay on preloaded .beam code with a fixed seed.",
        capability: VerbCapability::ReadOnly,
        runtime_cost: VerbRuntimeCost::HeavySlackGated,
        payload_class: VerbPayloadClass::SummaryCard,
    },
    VerbDescriptor {
        name: "dreamvm_incident_annotate",
        description: "Attach an attributed triage finding stamped with {agent, session_id, client_id} to an IncidentId.",
        capability: VerbCapability::ReadOnly,
        runtime_cost: VerbRuntimeCost::O1,
        payload_class: VerbPayloadClass::Scalar,
    },
    VerbDescriptor {
        name: "dreamvm_debug_arm_shadow",
        description: "Plan per-actor ShadowRing tail-call recording on a target process: returns the dreamvm_debug call to evaluate on a live node; nothing is armed by this server.",
        capability: VerbCapability::Mutating,
        runtime_cost: VerbRuntimeCost::O1,
        payload_class: VerbPayloadClass::Scalar,
    },
    VerbDescriptor {
        name: "dreamvm_debug_freeze",
        description: "Acquire a 120s auto-thaw process or tree freeze lease (node scope requires +D grant).",
        capability: VerbCapability::Mutating,
        runtime_cost: VerbRuntimeCost::O1,
        payload_class: VerbPayloadClass::Scalar,
    },
];

/// Most distinct reads one session remembers; the oldest is evicted first.
const MAX_READ_HISTORY: usize = 128;
/// Longest remembered read description; longer ones are cut at a character boundary.
const MAX_READ_ENTRY_BYTES: usize = 160;
/// Serialized-size cap of the session summary card (tool and resource).
const SESSION_SUMMARY_MAX_BYTES: usize = 2048;
/// Serialized-size cap of a `summary`-tier snapshot projection (tool and resource).
const SNAPSHOT_SUMMARY_MAX_BYTES: usize = 4096;

/// Bounded record of which evidence the session has read, kept in first-read order so a
/// compacted client sees what it read most recently. Every verb records through
/// [`ReadHistory::record`], the one place that enforces the bounds.
#[derive(Default)]
struct ReadHistory(Vec<String>);

impl ReadHistory {
    /// Records one read. A repeat moves to the newest position; at capacity the oldest entry is
    /// evicted.
    fn record(&mut self, entry: String) {
        let entry = entry[..entry.floor_char_boundary(MAX_READ_ENTRY_BYTES)].to_owned();
        self.0.retain(|seen| *seen != entry);
        if self.0.len() >= MAX_READ_HISTORY {
            self.0.remove(0);
        }
        self.0.push(entry);
    }

    /// The `n` most recent entries, oldest first.
    fn newest(&self, n: usize) -> impl Iterator<Item = &str> {
        self.0[self.0.len().saturating_sub(n)..]
            .iter()
            .map(String::as_str)
    }
}

fn json_len(value: &Value) -> usize {
    serde_json::to_string(value).map_or(usize::MAX, |encoded| encoded.len())
}

/// [`query_crashdump_value`] with the `summary` tier held to [`SNAPSHOT_SUMMARY_MAX_BYTES`] of
/// serialized JSON: the item limit shrinks until the projection fits, and a card that still does
/// not fit is reduced to its identity and counts. Either reduction adds a `summary_max_bytes`
/// truncation marker whose `omitted_bytes` is the serialized size the budget removed (the marker
/// itself excluded), and the budget check includes the marker.
fn query_snapshot(
    dump: &CrashDump,
    tier: SnapshotTier,
    sections: &[String],
    max_items: Option<usize>,
) -> Value {
    if tier != SnapshotTier::Summary {
        return query_crashdump_value(dump, tier, sections, max_items);
    }
    let start = max_items.unwrap_or(10);
    let mut limits: Vec<usize> = [start, 5, 3, 1, 0]
        .into_iter()
        .filter(|&limit| limit <= start)
        .collect();
    limits.dedup();
    let marker = |omitted: usize| {
        json!({
            "reason": "summary_max_bytes",
            "limit_bytes": SNAPSHOT_SUMMARY_MAX_BYTES,
            "omitted_bytes": omitted,
            "next_verbs": ["dreamvm_snapshot_query(tier: 'section', sections: [...])"],
        })
    };
    let mut requested_size = 0;
    for limit in limits {
        let mut card = query_crashdump_value(dump, tier, sections, Some(limit));
        let size = json_len(&card);
        if requested_size == 0 {
            requested_size = size;
        }
        if limit != start
            && let Some(markers) = card.get_mut("truncations").and_then(Value::as_array_mut)
        {
            markers.push(marker(requested_size.saturating_sub(size)));
        }
        if json_len(&card) <= SNAPSHOT_SUMMARY_MAX_BYTES {
            return card;
        }
    }
    let card = query_crashdump_value(dump, tier, sections, Some(0));
    let mut minimal = serde_json::Map::new();
    for key in ["magic", "version", "tier", "counts"] {
        if let Some(value) = card.get(key) {
            minimal.insert(key.to_owned(), value.clone());
        }
    }
    minimal.insert("tier".to_owned(), json!("summary"));
    let kept = json_len(&Value::Object(minimal.clone()));
    minimal.insert(
        "truncated".to_owned(),
        marker(requested_size.saturating_sub(kept)),
    );
    Value::Object(minimal)
}

/// Stateful session backing `dreamvm mcp`.
pub(crate) struct McpSession {
    session_id: String,
    client_id: String,
    allow_mutating: bool,
    dev_mode: bool,
    dump_path: Option<PathBuf>,
    dump: Option<CrashDump>,
    beam_paths: Vec<PathBuf>,
    sections_already_read: ReadHistory,
    pinned_findings: Vec<String>,
    planned_shadow_targets: BTreeSet<String>,
}

impl McpSession {
    pub(crate) fn new(args: &McpArgs) -> Result<Self, String> {
        // Resolve a symlinked dump once so a saved annotation lands on the real file.
        let dump_path = match args.dump {
            Some(ref p) => Some(
                std::fs::canonicalize(p)
                    .map_err(|e| format!("cannot resolve {}: {e}", p.display()))?,
            ),
            None => None,
        };
        let dump = if let Some(ref p) = dump_path {
            let raw = std::fs::read(p).map_err(|e| format!("cannot read {}: {e}", p.display()))?;
            Some(
                read_crashdump(raw.as_slice())
                    .map_err(|e| format!("invalid CBOR dump {}: {e}", p.display()))?,
            )
        } else {
            None
        };
        Ok(Self {
            session_id: args.session_id.clone(),
            client_id: String::from("mcp-client"),
            allow_mutating: args.allow_mutating,
            dev_mode: args.dev_mode,
            dump_path,
            dump,
            beam_paths: args.beam_paths.clone(),
            sections_already_read: ReadHistory::default(),
            pinned_findings: Vec::new(),
            planned_shadow_targets: BTreeSet::new(),
        })
    }

    fn build_session_summary_capped(&self, max_read: usize, max_findings: usize) -> Value {
        let mut grants = vec!["read_only"];
        if self.allow_mutating {
            grants.push("mutating");
        }
        if self.dev_mode {
            grants.push("dev_mode_plus_d");
        }
        let sid = &self.session_id[..self.session_id.floor_char_boundary(64)];
        let cid = &self.client_id[..self.client_id.floor_char_boundary(64)];
        let read_vec: Vec<&str> = self
            .sections_already_read
            .newest(max_read)
            .map(|s| &s[..s.floor_char_boundary(80)])
            .collect();
        let findings: Vec<&str> = self
            .pinned_findings
            .iter()
            .rev()
            .take(max_findings)
            .map(|s| &s[..s.floor_char_boundary(160)])
            .collect();
        let incident_ids: Vec<u64> = self
            .dump
            .as_ref()
            .map(|d| d.incidents.iter().map(|i| i.incident_id).take(16).collect())
            .unwrap_or_default();
        json!({
            "uri": "dreamvm://session/summary",
            "session_id": sid,
            "client_id": cid,
            "mode": if self.allow_mutating { "mutating" } else { "read_only" },
            "active_grants": grants,
            "dump_loaded": self.dump.is_some(),
            "known_incident_ids": incident_ids,
            "planned_shadow_count": self.planned_shadow_targets.len(),
            "sections_already_read": read_vec,
            "pinned_findings": findings,
        })
    }

    /// The session card shared by the `dreamvm_session_summary` tool and the
    /// `dreamvm://session/summary` resource: the fullest projection whose JSON fits 2 KiB.
    fn build_session_summary_bounded(&self) -> Value {
        for &(max_read, max_findings) in &[(24, 8), (12, 5), (8, 3), (4, 1), (0, 0)] {
            let val = self.build_session_summary_capped(max_read, max_findings);
            if json_len(&val) <= SESSION_SUMMARY_MAX_BYTES {
                return val;
            }
        }
        json!({ "uri": "dreamvm://session/summary" })
    }

    fn call_tool(&mut self, name: &str, args: &Value) -> Result<Value, Value> {
        match name {
            "dreamvm_verb_manifest" => {
                self.sections_already_read
                    .record(String::from("verb_manifest"));
                Ok(json!({
                    "verbs": VERB_MANIFEST,
                    "mode": if self.allow_mutating { "mutating" } else { "read_only" },
                    "next_verbs": [
                        "dreamvm_incident_info",
                        "dreamvm_snapshot_query",
                        "dreamvm_sim_check"
                    ]
                }))
            }
            "dreamvm_session_summary" => Ok(self.build_session_summary_bounded()),
            "dreamvm_incident_info" => {
                let Some(ref dump) = self.dump else {
                    return Err(json!({
                        "error": "no_snapshot_loaded",
                        "next_verbs": ["dreamvm_snapshot_query"]
                    }));
                };
                let inc_id = optional_u64(args, "incident_id")?
                    .or_else(|| dump.incidents.first().map(|i| i.incident_id))
                    .unwrap_or(1);
                let section = args
                    .get("section")
                    .and_then(Value::as_str)
                    .unwrap_or("summary");
                let Some(inc) = dump.incidents.iter().find(|i| i.incident_id == inc_id) else {
                    return Err(json!({
                        "error": "incident_not_found",
                        "incident_id": inc_id,
                        "known_incident_ids": dump.incidents.iter().map(|i| i.incident_id).collect::<Vec<_>>(),
                        "next_verbs": ["dreamvm_snapshot_query(tier: 'summary')"]
                    }));
                };
                self.sections_already_read
                    .record(format!("incident:{inc_id}:{section}"));
                let body = match section {
                    "summary" => json!({
                        "incident_id": inc.incident_id,
                        "crashed_pid": inc.crashed_pid,
                        "sched_id": inc.sched_id,
                        "exit_reason": inc.exit_reason,
                        "fingerprint": format!("{:#018x}", inc.fingerprint),
                        "occurrence": inc.occurrence,
                        "top_stitched_frames": inc.stitched_stack.iter().take(5).collect::<Vec<_>>(),
                        "shadow_frame_count": inc.shadow_frames.len(),
                        "recent_sender_count": inc.recent_senders.len(),
                        "next_verbs": [
                            "dreamvm_incident_info(section: 'recent_senders')",
                            "dreamvm_incident_info(section: 'shadow_ring')",
                            "dreamvm_sim_check"
                        ]
                    }),
                    "recent_senders" => json!({
                        "incident_id": inc.incident_id,
                        "recent_senders": inc.recent_senders,
                        "flight_excerpt": inc.events.iter().rev().take(8).collect::<Vec<_>>(),
                        "next_verbs": [
                            "dreamvm_incident_info(section: 'shadow_ring')",
                            "dreamvm_sim_check"
                        ]
                    }),
                    "shadow_ring" => json!({
                        "incident_id": inc.incident_id,
                        "shadow_frames": inc.shadow_frames.iter().take(16).collect::<Vec<_>>(),
                        "shadow_dropped": inc.shadow_dropped,
                        "stitched_stack": inc.stitched_stack.iter().take(12).collect::<Vec<_>>(),
                        "next_verbs": [
                            "dreamvm_sim_check",
                            "dreamvm_incident_annotate"
                        ]
                    }),
                    "flight_ring" => json!({
                        "incident_id": inc.incident_id,
                        "events": inc.events.iter().rev().take(24).collect::<Vec<_>>(),
                        "next_verbs": ["dreamvm_incident_info(section: 'wait_profile')"]
                    }),
                    "wait_profile" => json!({
                        "incident_id": inc.incident_id,
                        "wait_profile": inc.wait_profile,
                        "inspected_state": inc.inspected_state,
                        "next_verbs": ["dreamvm_incident_annotate"]
                    }),
                    "annotations" => json!({
                        "incident_id": inc.incident_id,
                        "annotations": inc.annotations,
                    }),
                    _ => json!({
                        "incident_id": inc.incident_id,
                        "exit_reason": inc.exit_reason,
                        "stitched_stack": inc.stitched_stack,
                        "shadow_frames": inc.shadow_frames,
                    }),
                };
                Ok(body)
            }
            "dreamvm_snapshot_query" => {
                let Some(ref dump) = self.dump else {
                    return Err(json!({ "error": "no_snapshot_loaded" }));
                };
                let tier = match args.get("tier") {
                    None => SnapshotTier::Summary,
                    Some(requested) => requested
                        .as_str()
                        .and_then(SnapshotTier::parse)
                        .ok_or_else(|| {
                            json!({
                                "error": "invalid_argument",
                                "argument": "tier",
                                "reason": format!(
                                    "tier must be one of the strings: summary, section, full; got {requested}"
                                ),
                            })
                        })?,
                };
                let sections: Vec<String> = args
                    .get("sections")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let max_items = args
                    .get("max_items")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize);
                let result = query_snapshot(dump, tier, &sections, max_items);
                self.sections_already_read.record(format!(
                    "snapshot:{}:{}",
                    tier.as_str(),
                    sections.join(",")
                ));
                Ok(result)
            }
            "dreamvm_sim_check" => {
                let mod_name = args
                    .get("module")
                    .and_then(Value::as_str)
                    .ok_or_else(|| json!({ "error": "missing_module" }))?;
                let fun_name = args
                    .get("function")
                    .and_then(Value::as_str)
                    .ok_or_else(|| json!({ "error": "missing_function" }))?;
                let seed = args.get("seed").and_then(Value::as_u64).unwrap_or(42);
                let mut int_args: Vec<i64> = Vec::new();
                for (i, v) in args
                    .get("args")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    match v.as_i64() {
                        Some(n) if RawWord::try_from_i64(n).is_some() => int_args.push(n),
                        _ => {
                            return Err(json!({
                                "error": "invalid_argument",
                                "index": i,
                                "reason": format!(
                                    "args[{i}] must be an integer in the small-integer range \
                                     [{SMALL_MIN}, {SMALL_MAX}], got {v}"
                                ),
                            }));
                        }
                    }
                }
                let mut extra_paths = self.beam_paths.clone();
                if let Some(bp) = args.get("beam_path").and_then(Value::as_str) {
                    extra_paths.push(PathBuf::from(bp));
                }
                let res =
                    run_counterfactual_sim(mod_name, fun_name, &int_args, seed, &extra_paths)?;
                self.sections_already_read
                    .record(format!("sim_check:{mod_name}:{fun_name}:seed={seed}"));
                Ok(res)
            }
            "dreamvm_incident_annotate" => {
                let want_persist = args.get("persist").and_then(Value::as_bool);
                if want_persist == Some(true) && !self.allow_mutating {
                    return Err(json!({
                        "error": "capability_refused",
                        "required_capability": "mutating",
                        "reason": "persisting incident annotations to disk requires --allow-mutating; omit persist for session-ephemeral notes",
                        "next_verbs": ["dreamvm_incident_annotate", "dreamvm_session_summary"]
                    }));
                }
                let Some(ref mut dump) = self.dump else {
                    return Err(json!({
                        "error": "no_snapshot_loaded",
                        "reason": "there is no incident to annotate; start the server with --dump FILE",
                        "next_verbs": ["dreamvm_snapshot_query"]
                    }));
                };
                let inc_id = optional_u64(args, "incident_id")?
                    .or_else(|| dump.incidents.first().map(|i| i.incident_id))
                    .unwrap_or(1);
                let known_incident_ids: Vec<u64> =
                    dump.incidents.iter().map(|i| i.incident_id).collect();
                let Some(inc) = dump.incidents.iter_mut().find(|i| i.incident_id == inc_id) else {
                    return Err(json!({
                        "error": "incident_not_found",
                        "incident_id": inc_id,
                        "known_incident_ids": known_incident_ids,
                        "next_verbs": ["dreamvm_snapshot_query(tier: 'summary')"]
                    }));
                };
                let summary = args
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let next_steps: Vec<String> = args
                    .get("proposed_next_steps")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .take(16)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let principal = format!("{{agent, {:?}, {:?}}}", self.session_id, self.client_id);
                let should_persist = self.allow_mutating && want_persist != Some(false);

                let previous_annotations = inc.annotations.clone();
                if inc.annotations.len() >= 64 {
                    inc.annotations.remove(0);
                }
                inc.annotations.push(
                    dreamvm_host_runtime::logging::crashdump::IncidentAnnotationEntry {
                        principal: principal.clone(),
                        summary: summary.clone(),
                        proposed_next_steps: next_steps,
                        timestamp_ns: unix_time_ns(),
                    },
                );
                let mut persisted = false;
                if should_persist && let Some(ref path) = self.dump_path {
                    let mut bytes = Vec::new();
                    let saved = write_crashdump(dump, &mut bytes)
                        .map_err(|e| format!("cannot encode the dump: {e}"))
                        .and_then(|()| {
                            replace_file_atomically(path, &bytes)
                                .map_err(|e| format!("cannot write {}: {e}", path.display()))
                        });
                    if let Err(reason) = saved {
                        // Keep memory and disk in agreement: the annotation is not recorded.
                        if let Some(inc) =
                            dump.incidents.iter_mut().find(|i| i.incident_id == inc_id)
                        {
                            inc.annotations = previous_annotations;
                        }
                        return Err(json!({
                            "error": "persist_failed",
                            "reason": reason,
                            "next_verbs": ["dreamvm_incident_annotate(persist: false)"]
                        }));
                    }
                    persisted = true;
                }
                if self.pinned_findings.len() >= 64 {
                    self.pinned_findings.remove(0);
                }
                self.pinned_findings
                    .push(format!("incident #{inc_id}: {summary}"));
                self.sections_already_read
                    .record(format!("annotated:{inc_id}"));
                Ok(json!({
                    "status": "annotated",
                    "incident_id": inc_id,
                    "principal": principal,
                    "persisted": persisted,
                    "pinned_findings_count": self.pinned_findings.len(),
                    "next_verbs": ["dreamvm_session_summary"]
                }))
            }
            "dreamvm_debug_arm_shadow" => {
                if !self.allow_mutating {
                    return Err(json!({
                        "error": "capability_refused",
                        "required_capability": "mutating",
                        "reason": "dreamvm mcp defaults to read_only; pass --allow-mutating to arm live actors",
                        "next_verbs": [
                            "dreamvm_incident_info(section: 'shadow_ring')",
                            "dreamvm_sim_check"
                        ]
                    }));
                }
                let target = args
                    .get("target")
                    .and_then(Value::as_str)
                    .unwrap_or("<0.1.0>");
                let head = args.get("head").and_then(Value::as_u64).unwrap_or(16) as usize;
                let tail = args.get("tail").and_then(Value::as_u64).unwrap_or(48) as usize;
                self.planned_shadow_targets.insert(target.to_owned());
                Ok(verb_arm_shadow_plan(target, head, tail))
            }
            "dreamvm_debug_freeze" => {
                if !self.allow_mutating {
                    return Err(json!({
                        "error": "capability_refused",
                        "required_capability": "mutating",
                        "reason": "dreamvm mcp defaults to read_only; pass --allow-mutating to freeze live actors",
                        "next_verbs": [
                            "dreamvm_snapshot_query(tier: 'summary')",
                            "dreamvm_sim_check"
                        ]
                    }));
                }
                let target = args
                    .get("target")
                    .and_then(Value::as_str)
                    .unwrap_or("<0.1.0>");
                let scope = match args.get("scope") {
                    None => FreezeScope::Process,
                    Some(Value::String(s)) if s == "process" => FreezeScope::Process,
                    Some(Value::String(s)) if s == "tree" => FreezeScope::Tree,
                    Some(Value::String(s)) if s == "node" => FreezeScope::Node,
                    Some(other) => {
                        return Err(json!({
                            "error": "invalid_scope",
                            "scope": other,
                            "reason": "scope must be one of the strings: process, tree, node",
                        }));
                    }
                };
                let lease_ms = args
                    .get("lease_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(120_000);
                verb_freeze_plan(target, scope, lease_ms, self.dev_mode)
            }
            _ => Err(json!({
                "error": "unknown_tool",
                "tool": name,
                "next_verbs": ["dreamvm_verb_manifest"]
            })),
        }
    }

    pub(crate) fn handle_rpc(&mut self, req: &Value) -> Option<Value> {
        let id = req.get("id").cloned();
        let method = req.get("method").and_then(Value::as_str);
        let id_is_valid = matches!(id, None | Some(Value::String(_) | Value::Number(_)));
        let (true, true, Some(method)) = (
            req.get("jsonrpc").and_then(Value::as_str) == Some("2.0"),
            id_is_valid,
            method,
        ) else {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": if id_is_valid { id.unwrap_or(Value::Null) } else { Value::Null },
                "error": {
                    "code": -32600,
                    "message": "invalid request: expected a JSON object with \"jsonrpc\": \"2.0\", a string \"method\", and a string or number \"id\" (omit \"id\" for a notification)"
                }
            }));
        };
        let params_ok = req.get("params").is_none_or(Value::is_object);
        if !params_ok || (method == "notifications/initialized" && id.is_some()) {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": id.unwrap_or(Value::Null),
                "error": {
                    "code": -32600,
                    "message": "invalid request: \"params\" must be an object when present, and notifications/initialized takes no \"id\""
                }
            }));
        }
        let params = req.get("params").unwrap_or(&Value::Null);

        if method == "notifications/initialized" || id.is_none() {
            return None;
        }
        let id_val = id.unwrap_or(Value::Null);

        match method {
            "initialize" => {
                if let Some(cid) = params
                    .get("clientInfo")
                    .and_then(|c| c.get("name"))
                    .and_then(Value::as_str)
                {
                    self.client_id = cid.to_owned();
                }
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "result": {
                        "protocolVersion": "2024-11-05",
                        "capabilities": {
                            "tools": {},
                            "resources": {}
                        },
                        "serverInfo": {
                            "name": "dreamvm-mcp",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    }
                }))
            }
            "tools/list" => {
                let tools: Vec<Value> = VERB_MANIFEST
                    .iter()
                    .map(|v| {
                        json!({
                            "name": v.name,
                            "description": v.description,
                            "annotations": {
                                "capability": v.capability,
                                "runtime_cost": v.runtime_cost,
                                "payload_class": v.payload_class,
                            },
                            "inputSchema": { "type": "object" }
                        })
                    })
                    .collect();
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "result": { "tools": tools }
                }))
            }
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").unwrap_or(&Value::Null);
                match self.call_tool(name, args) {
                    Ok(payload) => Some(json!({
                        "jsonrpc": "2.0",
                        "id": id_val,
                        "result": {
                            "isError": false,
                            "structuredContent": payload,
                            "content": [{
                                "type": "text",
                                "text": serde_json::to_string(&payload).unwrap_or_default()
                            }]
                        }
                    })),
                    Err(err_payload) => Some(json!({
                        "jsonrpc": "2.0",
                        "id": id_val,
                        "result": {
                            "isError": true,
                            "structuredContent": err_payload,
                            "content": [{
                                "type": "text",
                                "text": serde_json::to_string(&err_payload).unwrap_or_default()
                            }]
                        }
                    })),
                }
            }
            "resources/list" => Some(json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "result": {
                    "resources": [
                        {
                            "uri": "dreamvm://session/summary",
                            "name": "Compaction-Resilient Session Summary (<= 2 KiB)",
                            "mimeType": "application/json"
                        },
                        {
                            "uri": "dreamvm://snapshot/summary",
                            "name": "Snapshot Summary Card (<= 4 KiB)",
                            "mimeType": "application/json"
                        }
                    ]
                }
            })),
            "resources/read" => {
                let Some(uri) = params.get("uri").and_then(Value::as_str) else {
                    return Some(rpc_error(
                        id_val,
                        -32602,
                        "invalid params: resources/read needs a string \"uri\"",
                        Value::Null,
                    ));
                };
                let text = match uri {
                    "dreamvm://session/summary" => {
                        serde_json::to_string(&self.build_session_summary_bounded())
                    }
                    "dreamvm://snapshot/summary" => match self.dump {
                        Some(ref d) => serde_json::to_string(&query_snapshot(
                            d,
                            SnapshotTier::Summary,
                            &[],
                            None,
                        )),
                        None => {
                            return Some(rpc_error(
                                id_val,
                                MCP_RESOURCE_NOT_FOUND,
                                "no snapshot is loaded; start the server with --dump FILE",
                                json!({ "uri": uri, "error": "no_snapshot_loaded" }),
                            ));
                        }
                    },
                    _ => {
                        return Some(rpc_error(
                            id_val,
                            MCP_RESOURCE_NOT_FOUND,
                            &format!(
                                "unknown resource uri {uri}; resources/list names the available resources"
                            ),
                            json!({ "uri": uri, "error": "unknown_resource_uri" }),
                        ));
                    }
                };
                let text = match text {
                    Ok(text) => text,
                    Err(e) => {
                        return Some(rpc_error(
                            id_val,
                            -32603,
                            &format!("cannot encode resource {uri}: {e}"),
                            Value::Null,
                        ));
                    }
                };
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "result": {
                        "contents": [{
                            "uri": uri,
                            "mimeType": "application/json",
                            "text": text
                        }]
                    }
                }))
            }
            _ => Some(json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "error": {
                    "code": -32601,
                    "message": format!("method not found: {method}")
                }
            })),
        }
    }
}

/// MCP's "resource not found" JSON-RPC error code.
const MCP_RESOURCE_NOT_FOUND: i64 = -32002;

fn rpc_error(id: Value, code: i64, message: &str, data: Value) -> Value {
    let mut error = json!({ "code": code, "message": message });
    if !data.is_null() {
        error["data"] = data;
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": error })
}

fn run_counterfactual_sim(
    mod_name: &str,
    fun_name: &str,
    int_args: &[i64],
    seed: u64,
    beam_paths: &[PathBuf],
) -> Result<Value, Value> {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    let mut loaded: BTreeMap<u32, PathBuf> = BTreeMap::new();
    for p in beam_paths {
        preload_sim_beams(&atoms, &mut cs, p, &mut loaded).map_err(|reason| {
            json!({
                "error": "invalid_beam_path",
                "reason": reason,
            })
        })?;
    }
    let cs_arc = Arc::new(cs);
    let mut sim = SimCluster::with_code_and_atoms(2, seed, Arc::clone(&cs_arc), Arc::clone(&atoms));
    let det_args: Vec<DetachedTerm> = int_args
        .iter()
        .map(|&v| DetachedTerm::immediate(RawWord::small(v)))
        .collect();
    let root_pid = sim.spawn_beam_mfa(mod_name, fun_name, &det_args);
    let turns = sim.run_until_quiescent(1_000, SIM_TURN_LIMIT);
    let outcome = sim
        .completed_record(root_pid)
        .map(|r| {
            if r.uncaught_exception.is_some() {
                format!("crashed:{:?}", r.exit_reason)
            } else {
                format!("completed:{:?}", r.normal_return)
            }
        })
        .unwrap_or_else(|| {
            if let Some(code) = sim.halt_status() {
                format!("halted:{code}")
            } else if turns >= SIM_TURN_LIMIT {
                String::from("turn_limit_reached")
            } else {
                String::from("quiescent_waiting")
            }
        });
    Ok(json!({
        "seed": seed,
        "module": mod_name,
        "function": fun_name,
        "turns": turns,
        "virtual_ms": sim.virtual_ms(),
        "outcome": outcome,
        "next_verbs": ["dreamvm_incident_annotate"]
    }))
}

/// Upper bound on scheduler turns for one `dreamvm_sim_check` run.
const SIM_TURN_LIMIT: usize = 20_000;

/// Registers every `.beam` file under `path` (a file, or a directory read in
/// name order) and names the first path that cannot be read or loaded. `loaded` spans every path
/// of one request, so a module defined twice anywhere in it is rejected.
fn preload_sim_beams(
    atoms: &AtomTable,
    cs: &mut CodeServer,
    path: &Path,
    loaded: &mut BTreeMap<u32, PathBuf>,
) -> Result<(), String> {
    let mut files = Vec::new();
    if path.is_dir() {
        let entries = std::fs::read_dir(path)
            .map_err(|e| format!("cannot read directory {}: {e}", path.display()))?;
        for entry in entries {
            let ep = entry
                .map_err(|e| format!("cannot list directory {}: {e}", path.display()))?
                .path();
            if ep.extension().and_then(|s| s.to_str()) == Some("beam") {
                files.push(ep);
            }
        }
        files.sort();
    } else if path.extension().and_then(|s| s.to_str()) == Some("beam") {
        files.push(path.to_path_buf());
    } else {
        return Err(format!(
            "{} is neither a directory nor a .beam file; pass a .beam file or a directory of them",
            path.display()
        ));
    }
    for file in files {
        let bytes =
            std::fs::read(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
        let module = beam_loader::load_beam_module(&bytes, atoms)
            .map_err(|e| format!("cannot load {} as a BEAM module: {e:?}", file.display()))?;
        if let Some(first) = loaded.insert(module.name_atom, file.clone()) {
            return Err(format!(
                "{} and {} define the same module; remove one of them",
                first.display(),
                file.display()
            ));
        }
        let _ = cs.register_module(module);
    }
    Ok(())
}

/// Replaces `path` with `bytes` through a temporary file in the same directory and a rename, so
/// a failed write leaves the existing file untouched. The replacement keeps the original's
/// permissions.
fn replace_file_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let permissions = std::fs::metadata(path)?.permissions();
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    staged.write_all(bytes)?;
    staged.as_file().set_permissions(permissions)?;
    staged.as_file().sync_all()?;
    staged.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Reads an optional unsigned integer argument; a supplied value of any other type is an error.
fn optional_u64(args: &Value, key: &str) -> Result<Option<u64>, Value> {
    match args.get(key) {
        None => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| {
            json!({
                "error": "invalid_argument",
                "argument": key,
                "reason": format!("{key} must be a non-negative integer, got {v}"),
            })
        }),
    }
}

fn unix_time_ns() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

/// Largest MCP request body on either transport: a `Content-Length` body, or one newline-delimited
/// JSON line.
const MAX_MCP_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// Longest `Content-Length`-framing header line.
const MAX_MCP_HEADER_LINE_BYTES: usize = 8 * 1024;
/// Most header lines in one `Content-Length` frame.
const MAX_MCP_HEADERS: usize = 64;

fn invalid_data(message: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message)
}

fn parse_header_kv(trimmed: &str) -> Option<(&str, &str)> {
    let (k, v) = trimmed.split_once(':')?;
    let key = k.trim();
    if key.is_empty() || key.starts_with('{') || key.contains('"') {
        return None;
    }
    Some((key, v.trim()))
}

fn parse_content_length(value: &str) -> std::io::Result<usize> {
    value
        .parse::<usize>()
        .map_err(|e| invalid_data(format!("invalid Content-Length: {e}")))
}

/// Reads one `\n`-terminated line into `line` without buffering more than `limit` bytes, and
/// returns the byte count (0 at end of input). A longer line is an error, not a truncation.
fn read_bounded_line(
    reader: &mut impl BufRead,
    line: &mut String,
    limit: usize,
    what: &str,
) -> std::io::Result<usize> {
    line.clear();
    let mut bytes = Vec::new();
    let n = std::io::Read::take(&mut *reader, limit as u64 + 1).read_until(b'\n', &mut bytes)?;
    if n > limit {
        return Err(invalid_data(format!("MCP {what} exceeds {limit} bytes")));
    }
    *line = String::from_utf8(bytes).map_err(|_| invalid_data("MCP input is not UTF-8"))?;
    Ok(n)
}

fn serve_mcp_lines(
    mut reader: impl BufRead,
    mut writer: impl Write,
    session: &mut McpSession,
) -> std::io::Result<()> {
    let mut line = String::new();
    loop {
        // The first line is either a whole newline-delimited request or the first frame header.
        let n = read_bounded_line(&mut reader, &mut line, MAX_MCP_FRAME_BYTES, "request line")?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !trimmed.starts_with('{')
            && let Some((first_k, first_v)) = parse_header_kv(trimmed)
        {
            if n > MAX_MCP_HEADER_LINE_BYTES {
                return Err(invalid_data(format!(
                    "MCP header line exceeds {MAX_MCP_HEADER_LINE_BYTES} bytes"
                )));
            }
            let mut content_len: Option<usize> = None;
            if first_k.eq_ignore_ascii_case("content-length") {
                content_len = Some(parse_content_length(first_v)?);
            }
            // Read remaining headers until blank `\r\n` / `\n` line.
            let mut headers = 1;
            loop {
                let mut hdr = String::new();
                let hn = read_bounded_line(
                    &mut reader,
                    &mut hdr,
                    MAX_MCP_HEADER_LINE_BYTES,
                    "header line",
                )?;
                if hn == 0 || hdr.trim().is_empty() {
                    break;
                }
                headers += 1;
                if headers > MAX_MCP_HEADERS {
                    return Err(invalid_data(format!(
                        "MCP frame has more than {MAX_MCP_HEADERS} headers"
                    )));
                }
                if let Some((hk, hv)) = parse_header_kv(hdr.trim())
                    && hk.eq_ignore_ascii_case("content-length")
                {
                    content_len = Some(parse_content_length(hv)?);
                }
            }
            let len = content_len
                .ok_or_else(|| invalid_data("missing Content-Length header in MCP frame"))?;
            if len > MAX_MCP_FRAME_BYTES {
                return Err(invalid_data(format!(
                    "MCP Content-Length {len} exceeds {MAX_MCP_FRAME_BYTES} byte limit"
                )));
            }
            let mut body = vec![0u8; len];
            reader.read_exact(&mut body)?;
            let val: Value = serde_json::from_slice(&body).map_err(invalid_data)?;
            if let Some(resp) = session.handle_rpc(&val) {
                let out_bytes = serde_json::to_vec(&resp).map_err(invalid_data)?;
                write!(writer, "Content-Length: {}\r\n\r\n", out_bytes.len())?;
                writer.write_all(&out_bytes)?;
                writer.flush()?;
            }
            continue;
        }
        let req: Value = serde_json::from_str(trimmed).map_err(invalid_data)?;
        if let Some(resp) = session.handle_rpc(&req) {
            let encoded = serde_json::to_string(&resp).map_err(invalid_data)?;
            writeln!(writer, "{encoded}")?;
            writer.flush()?;
        }
    }
    Ok(())
}

/// Dispatches `dreamvm mcp`.
pub(crate) fn dispatch(args: McpArgs) -> ExitCode {
    if let Some(addr) = args.listen {
        let is_loopback = match addr.ip() {
            IpAddr::V4(v4) => v4.is_loopback(),
            IpAddr::V6(v6) => v6.is_loopback(),
        };
        if !is_loopback && !args.allow_remote {
            eprintln!(
                "dreamvm mcp: refusing non-loopback bind {addr} without --allow-remote (default: 127.0.0.1)"
            );
            return ExitCode::from(crate::EXIT_USAGE);
        }
    }
    let mut session = match McpSession::new(&args) {
        Ok(s) => s,
        Err(msg) => {
            eprintln!("dreamvm mcp: {msg}");
            return ExitCode::from(crate::EXIT_LOAD_ERROR);
        }
    };
    if let Some(addr) = args.listen {
        let listener = match TcpListener::bind(addr) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("dreamvm mcp: bind {addr} failed: {e}");
                return ExitCode::from(crate::EXIT_LOAD_ERROR);
            }
        };
        let Ok((stream, _)) = listener.accept() else {
            return ExitCode::from(crate::EXIT_LOAD_ERROR);
        };
        let Ok(writer) = stream.try_clone() else {
            return ExitCode::from(crate::EXIT_LOAD_ERROR);
        };
        if let Err(e) = serve_mcp_lines(BufReader::new(stream), writer, &mut session) {
            eprintln!("dreamvm mcp: stream error: {e}");
            return ExitCode::from(crate::EXIT_INTERNAL);
        }
    } else {
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        if let Err(e) = serve_mcp_lines(stdin.lock(), stdout.lock(), &mut session) {
            eprintln!("dreamvm mcp: stdio error: {e}");
            return ExitCode::from(crate::EXIT_INTERNAL);
        }
    }
    ExitCode::from(crate::EXIT_SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_host_runtime::logging::crashdump::IncidentEntry;

    fn incident(id: u64) -> IncidentEntry {
        IncidentEntry {
            incident_id: id,
            timestamp_ns: 1,
            crashed_pid: "<0.1.0>".to_owned(),
            sched_id: 0,
            exit_reason: "boom".to_owned(),
            fingerprint: 1,
            occurrence: 1,
            recent_senders: Vec::new(),
            events: Vec::new(),
            wait_profile: None,
            native_backtrace: None,
            inspected_state: None,
            stitched_stack: Vec::new(),
            shadow_frames: Vec::new(),
            shadow_dropped: 0,
            annotations: Vec::new(),
        }
    }

    fn session(dir: &Path, allow_mutating: bool) -> (McpSession, PathBuf) {
        let mut dump = CrashDump::new("boom", "2026-11-23T00:00:00Z", "DREAM test");
        dump.incidents.push(incident(7));
        let path = dir.join("incident.dump");
        let mut bytes = Vec::new();
        write_crashdump(&dump, &mut bytes).expect("encode");
        std::fs::write(&path, bytes).expect("write dump");
        let args = McpArgs {
            stdio: true,
            listen: None,
            allow_remote: false,
            dump: Some(path.clone()),
            beam_paths: Vec::new(),
            allow_mutating,
            dev_mode: false,
            session_id: "s".to_owned(),
        };
        (McpSession::new(&args).expect("session"), path)
    }

    fn annotate(s: &mut McpSession, id: u64) -> Result<Value, Value> {
        s.call_tool(
            "dreamvm_incident_annotate",
            &json!({ "incident_id": id, "summary": "note" }),
        )
    }

    #[test]
    fn failed_persist_keeps_the_original_dump_and_the_session_unchanged() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let (mut s, path) = session(tmp.path(), true);
        let before = std::fs::read(&path).unwrap();
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let denied = std::fs::write(tmp.path().join("probe"), b"x").is_err();
        let res = annotate(&mut s, 7);
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        if !denied {
            return; // privileged user: the directory stays writable
        }
        assert_eq!(res.unwrap_err()["error"], "persist_failed");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(s.dump.as_ref().unwrap().incidents[0].annotations.is_empty());
        assert!(s.pinned_findings.is_empty());
    }

    #[test]
    fn persisted_annotation_replaces_the_dump_with_a_timestamp() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut s, path) = session(tmp.path(), true);
        let res = annotate(&mut s, 7).unwrap();
        assert_eq!(res["persisted"], true);
        let disk = read_crashdump(std::fs::read(&path).unwrap().as_slice()).unwrap();
        assert_eq!(disk.incidents[0].annotations.len(), 1);
        assert!(disk.incidents[0].annotations[0].timestamp_ns > 0);
        let leftovers = std::fs::read_dir(tmp.path()).unwrap().count();
        assert_eq!(leftovers, 1, "temporary file must not remain");
    }

    #[test]
    fn annotating_an_unknown_incident_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut s, _) = session(tmp.path(), false);
        let err = annotate(&mut s, 99).unwrap_err();
        assert_eq!(err["error"], "incident_not_found");
        assert!(s.pinned_findings.is_empty());
    }

    #[test]
    fn freeze_rejects_an_unknown_scope_and_shadow_count_is_a_plan_count() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut s, _) = session(tmp.path(), true);
        let err = s
            .call_tool("dreamvm_debug_freeze", &json!({ "scope": "cluster" }))
            .unwrap_err();
        assert_eq!(err["error"], "invalid_scope");
        s.call_tool("dreamvm_debug_arm_shadow", &json!({})).unwrap();
        assert_eq!(s.build_session_summary_bounded()["planned_shadow_count"], 1);
    }

    #[test]
    fn sim_check_rejects_integers_outside_the_small_range() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut s, _) = session(tmp.path(), false);
        let err = s
            .call_tool(
                "dreamvm_sim_check",
                &json!({ "module": "m", "function": "f", "args": [i64::MAX] }),
            )
            .unwrap_err();
        assert_eq!(err["error"], "invalid_argument");
    }

    #[test]
    fn sim_check_names_an_unreadable_beam_path() {
        let tmp = tempfile::tempdir().unwrap();
        let bad = tmp.path().join("broken.beam");
        std::fs::write(&bad, b"not a beam").unwrap();
        let err = run_counterfactual_sim("m", "f", &[], 1, &[bad]).unwrap_err();
        assert_eq!(err["error"], "invalid_beam_path");
        assert!(err["reason"].as_str().unwrap().contains("broken.beam"));
    }

    #[test]
    fn rpc_envelope_is_validated() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut s, _) = session(tmp.path(), false);
        let bad = s
            .handle_rpc(&json!({ "id": 1, "method": "tools/list" }))
            .unwrap();
        assert_eq!(bad["error"]["code"], -32600);
        let no_method = s.handle_rpc(&json!({ "jsonrpc": "2.0", "id": 2 })).unwrap();
        assert_eq!(no_method["error"]["code"], -32600);
        assert_eq!(no_method["id"], 2);
        let not_object = s.handle_rpc(&json!([1, 2])).unwrap();
        assert_eq!(not_object["error"]["code"], -32600);
        assert!(
            s.handle_rpc(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
                .is_none()
        );
        assert!(
            s.handle_rpc(&json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }))
                .is_some()
        );
    }

    #[test]
    fn persisted_annotation_keeps_permissions_and_follows_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let tmp = tempfile::tempdir().unwrap();
        let (_, real) = session(tmp.path(), true);
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = tmp.path().join("link.dump");
        symlink(&real, &link).unwrap();
        let args = McpArgs {
            stdio: true,
            listen: None,
            allow_remote: false,
            dump: Some(link.clone()),
            beam_paths: Vec::new(),
            allow_mutating: true,
            dev_mode: false,
            session_id: "s".to_owned(),
        };
        let mut s = McpSession::new(&args).unwrap();
        assert_eq!(annotate(&mut s, 7).unwrap()["persisted"], true);
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let mode = std::fs::metadata(&real).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let disk = read_crashdump(std::fs::read(&real).unwrap().as_slice()).unwrap();
        assert_eq!(disk.incidents[0].annotations.len(), 1);
    }

    #[test]
    fn supplied_arguments_of_the_wrong_type_are_rejected_not_defaulted() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut s, _) = session(tmp.path(), true);
        let err = s
            .call_tool("dreamvm_incident_annotate", &json!({ "incident_id": "99" }))
            .unwrap_err();
        assert_eq!(err["error"], "invalid_argument");
        assert!(s.dump.as_ref().unwrap().incidents[0].annotations.is_empty());
        let err = s
            .call_tool("dreamvm_debug_freeze", &json!({ "scope": null }))
            .unwrap_err();
        assert_eq!(err["error"], "invalid_scope");
    }

    #[test]
    fn params_must_be_an_object_and_initialized_takes_no_id() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut s, _) = session(tmp.path(), false);
        let r = s
            .handle_rpc(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": 42 }))
            .unwrap();
        assert_eq!(r["error"]["code"], -32600);
        let r = s
            .handle_rpc(
                &json!({ "jsonrpc": "2.0", "id": 2, "method": "notifications/initialized" }),
            )
            .unwrap();
        assert_eq!(r["error"]["code"], -32600);
    }

    fn snapshot_text(s: &mut McpSession, args: Value) -> Result<Value, Value> {
        s.call_tool("dreamvm_snapshot_query", &args)
    }

    #[test]
    fn unknown_snapshot_tier_is_rejected_and_never_recorded() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut s, _) = session(tmp.path(), false);
        for bad in [json!("sumary"), json!(5), json!(null)] {
            let err = snapshot_text(&mut s, json!({ "tier": bad })).unwrap_err();
            assert_eq!(err["error"], "invalid_argument");
            assert_eq!(err["argument"], "tier");
            assert!(
                err["reason"]
                    .as_str()
                    .unwrap()
                    .contains("summary, section, full")
            );
        }
        assert_eq!(s.sections_already_read.newest(10).count(), 0);
        snapshot_text(
            &mut s,
            json!({ "tier": "section", "sections": ["modules"] }),
        )
        .unwrap();
        assert_eq!(
            s.sections_already_read.newest(10).collect::<Vec<_>>(),
            ["snapshot:section:modules"]
        );
    }

    #[test]
    fn snapshot_summary_is_held_to_its_byte_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut s, _) = session(tmp.path(), false);
        // Six incidents of ~0.9 KB each: five cards overflow 4 KiB, three fit.
        let dump = s.dump.as_mut().unwrap();
        dump.incidents.clear();
        for id in 1..=6 {
            let mut inc = incident(id);
            inc.recent_senders = (0..30).map(|n| format!("<0.{n}.0>-{id:0>20}")).collect();
            dump.incidents.push(inc);
        }
        let card = snapshot_text(&mut s, json!({})).unwrap();
        assert!(
            json_len(&card) <= SNAPSHOT_SUMMARY_MAX_BYTES,
            "{}",
            json_len(&card)
        );
        assert_eq!(card["incidents"].as_array().unwrap().len(), 3);
        assert_eq!(card["counts"]["incidents"], 6);
        // The byte budget removed incidents, so the card says so.
        let marker = card["truncations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["reason"] == "summary_max_bytes")
            .expect("budget trimming leaves a marker");
        assert!(marker["omitted_bytes"].as_u64().unwrap() > 0, "{marker}");

        // Unbounded identity text cannot fit at any item limit: only counts and a marker remain.
        s.dump.as_mut().unwrap().slogan = "x".repeat(10_000);
        let card = snapshot_text(&mut s, json!({ "tier": "summary" })).unwrap();
        assert!(json_len(&card) <= SNAPSHOT_SUMMARY_MAX_BYTES);
        assert_eq!(card["truncated"]["reason"], "summary_max_bytes");
        assert!(
            card["truncated"]["omitted_bytes"].as_u64().unwrap() > 10_000,
            "the fallback reports what it dropped: {card}"
        );
        assert_eq!(card["counts"]["incidents"], 6);
        assert!(card.get("slogan").is_none());
        // The resource route returns the same bounded projection.
        let resource = s
            .handle_rpc(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "resources/read",
                "params": { "uri": "dreamvm://snapshot/summary" }
            }))
            .unwrap();
        let text = resource["result"]["contents"][0]["text"].as_str().unwrap();
        assert!(text.len() <= SNAPSHOT_SUMMARY_MAX_BYTES);
        assert_eq!(serde_json::from_str::<Value>(text).unwrap(), card);
    }

    #[test]
    fn read_history_is_bounded_where_it_is_recorded() {
        let mut history = ReadHistory::default();
        for n in 0..(MAX_READ_HISTORY + 20) {
            history.record(format!("entry-{n}-{}", "é".repeat(400)));
        }
        assert_eq!(history.newest(usize::MAX).count(), MAX_READ_HISTORY);
        assert!(
            history
                .newest(usize::MAX)
                .all(|e| e.len() <= MAX_READ_ENTRY_BYTES)
        );
        assert!(
            history
                .newest(usize::MAX)
                .next()
                .unwrap()
                .starts_with("entry-20-")
        );
        // A repeat moves to the newest slot instead of growing the history.
        history.record("entry-21-é".to_owned() + &"é".repeat(400));
        assert_eq!(history.newest(usize::MAX).count(), MAX_READ_HISTORY);
        assert!(history.newest(1).next().unwrap().starts_with("entry-21-"));
    }

    #[test]
    fn every_verb_records_through_the_bounded_history_and_summary_stays_in_2kib() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut s, _) = session(tmp.path(), false);
        for n in 0..300 {
            let sections = json!([format!("{n}-{}", "s".repeat(300))]);
            snapshot_text(&mut s, json!({ "tier": "section", "sections": sections })).unwrap();
        }
        assert_eq!(
            s.sections_already_read.newest(usize::MAX).count(),
            MAX_READ_HISTORY
        );
        let by_tool = s.call_tool("dreamvm_session_summary", &json!({})).unwrap();
        assert!(
            json_len(&by_tool) <= SESSION_SUMMARY_MAX_BYTES,
            "{}",
            json_len(&by_tool)
        );
        let resource = s
            .handle_rpc(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "resources/read",
                "params": { "uri": "dreamvm://session/summary" }
            }))
            .unwrap();
        let text = resource["result"]["contents"][0]["text"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<Value>(text).unwrap(), by_tool);
        // The card keeps the most recently read entries.
        let shown = by_tool["sections_already_read"].as_array().unwrap();
        assert!(!shown.is_empty());
        assert!(
            shown
                .last()
                .unwrap()
                .as_str()
                .unwrap()
                .starts_with("snapshot:section:299-")
        );
    }

    #[test]
    fn resource_failures_are_json_rpc_errors_not_contents() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut s, _) = session(tmp.path(), false);
        let read = |s: &mut McpSession, params: Value| {
            s.handle_rpc(&json!({
                "jsonrpc": "2.0", "id": 5, "method": "resources/read", "params": params
            }))
            .unwrap()
        };
        let unknown = read(&mut s, json!({ "uri": "dreamvm://nope" }));
        assert!(unknown.get("result").is_none());
        assert_eq!(unknown["error"]["code"], MCP_RESOURCE_NOT_FOUND);
        assert_eq!(unknown["error"]["data"]["uri"], "dreamvm://nope");
        assert!(
            unknown["error"]["message"]
                .as_str()
                .unwrap()
                .contains("resources/list")
        );
        let missing = read(&mut s, json!({}));
        assert_eq!(missing["error"]["code"], -32602);
        s.dump = None;
        let absent = read(&mut s, json!({ "uri": "dreamvm://snapshot/summary" }));
        assert_eq!(absent["error"]["code"], MCP_RESOURCE_NOT_FOUND);
        assert_eq!(absent["error"]["data"]["error"], "no_snapshot_loaded");
        assert!(
            absent["error"]["message"]
                .as_str()
                .unwrap()
                .contains("--dump")
        );
    }

    fn serve(input: Vec<u8>) -> (std::io::Result<()>, String) {
        let tmp = tempfile::tempdir().unwrap();
        let (mut s, _) = session(tmp.path(), false);
        let mut out = Vec::new();
        let result = serve_mcp_lines(std::io::Cursor::new(input), &mut out, &mut s);
        (result, String::from_utf8(out).unwrap())
    }

    #[test]
    fn both_transports_answer_requests_within_the_bounds() {
        let ping = br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let (result, out) = serve([ping.as_slice(), b"\n"].concat());
        result.unwrap();
        assert!(out.contains("\"id\":1"), "{out}");

        let framed = [
            format!("Content-Length: {}\r\n\r\n", ping.len()).as_bytes(),
            ping,
        ]
        .concat();
        let (result, out) = serve(framed);
        result.unwrap();
        assert!(out.starts_with("Content-Length: "), "{out}");
    }

    #[test]
    fn oversized_input_is_rejected_in_both_framing_modes_before_it_is_buffered() {
        // Newline-delimited: a line past the body cap, with no newline in sight.
        let mut line = br#"{"jsonrpc":"2.0","method":""#.to_vec();
        line.resize(MAX_MCP_FRAME_BYTES + 1024, b'a');
        let (result, out) = serve(line);
        let err = result.unwrap_err();
        assert!(err.to_string().contains("request line exceeds"), "{err}");
        assert!(out.is_empty());

        // Content-Length: a body longer than the cap is refused without reading it.
        let framed = format!("Content-Length: {}\r\n\r\n", MAX_MCP_FRAME_BYTES + 1);
        let err = serve(framed.into_bytes()).0.unwrap_err();
        assert!(err.to_string().contains("exceeds"), "{err}");

        // Content-Length: a header line without a newline cannot grow past its cap.
        let mut header = b"Content-Length: 2\r\nX-Pad: ".to_vec();
        header.resize(header.len() + MAX_MCP_HEADER_LINE_BYTES * 2, b'a');
        let err = serve(header).0.unwrap_err();
        assert!(err.to_string().contains("header line exceeds"), "{err}");

        // The first header is held to the same cap as later ones.
        let mut first = b"X-Pad: ".to_vec();
        first.resize(MAX_MCP_HEADER_LINE_BYTES * 2, b'a');
        first.extend_from_slice(b"\r\nContent-Length: 2\r\n\r\n{}");
        let err = serve(first).0.unwrap_err();
        assert!(err.to_string().contains("header line exceeds"), "{err}");

        // Content-Length: an endless run of short headers stops at the header-count cap.
        let mut many = b"Content-Length: 2\r\n".to_vec();
        for n in 0..=MAX_MCP_HEADERS {
            many.extend_from_slice(format!("X-{n}: v\r\n").as_bytes());
        }
        many.extend_from_slice(b"\r\n{}");
        let err = serve(many).0.unwrap_err();
        assert!(err.to_string().contains("more than"), "{err}");
    }
}
