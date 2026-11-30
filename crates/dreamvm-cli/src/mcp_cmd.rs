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

/// Stateful session backing `dreamvm mcp`.
pub(crate) struct McpSession {
    session_id: String,
    client_id: String,
    allow_mutating: bool,
    dev_mode: bool,
    dump_path: Option<PathBuf>,
    dump: Option<CrashDump>,
    beam_paths: Vec<PathBuf>,
    sections_already_read: BTreeSet<String>,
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
            sections_already_read: BTreeSet::new(),
            pinned_findings: Vec::new(),
            planned_shadow_targets: BTreeSet::new(),
        })
    }

    fn build_session_summary(&self) -> Value {
        self.build_session_summary_capped(24, 8)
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
            .iter()
            .take(max_read)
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

    fn build_session_summary_bounded_json(&self) -> String {
        for &(max_read, max_findings) in &[(24, 8), (12, 5), (8, 3), (4, 1), (0, 0)] {
            let val = self.build_session_summary_capped(max_read, max_findings);
            let encoded = serde_json::to_string(&val).unwrap_or_default();
            if encoded.len() <= 2048 {
                return encoded;
            }
        }
        String::from("{\"uri\":\"dreamvm://session/summary\"}")
    }

    fn call_tool(&mut self, name: &str, args: &Value) -> Result<Value, Value> {
        match name {
            "dreamvm_verb_manifest" => {
                self.sections_already_read
                    .insert(String::from("verb_manifest"));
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
            "dreamvm_session_summary" => Ok(self.build_session_summary()),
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
                    .insert(format!("incident:{inc_id}:{section}"));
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
                let tier_s = args
                    .get("tier")
                    .and_then(Value::as_str)
                    .unwrap_or("summary");
                let tier = SnapshotTier::parse(tier_s).unwrap_or(SnapshotTier::Summary);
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
                self.sections_already_read
                    .insert(format!("snapshot:{tier_s}:{}", sections.join(",")));
                Ok(query_crashdump_value(dump, tier, &sections, max_items))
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
                    .insert(format!("sim_check:{mod_name}:{fun_name}:seed={seed}"));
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
                if self.sections_already_read.len() < 128 {
                    self.sections_already_read
                        .insert(format!("annotated:{inc_id}"));
                }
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
                            "version": "0.1.0-dev"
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
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
                let text = match uri {
                    "dreamvm://session/summary" => self.build_session_summary_bounded_json(),
                    "dreamvm://snapshot/summary" => {
                        let body = match self.dump {
                            Some(ref d) => {
                                query_crashdump_value(d, SnapshotTier::Summary, &[], None)
                            }
                            None => json!({ "error": "no_snapshot_loaded" }),
                        };
                        serde_json::to_string(&body).unwrap_or_default()
                    }
                    _ => serde_json::to_string(&json!({
                        "error": "unknown_resource_uri",
                        "uri": uri
                    }))
                    .unwrap_or_default(),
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

const MAX_MCP_FRAME_BYTES: usize = 4 * 1024 * 1024;

fn parse_header_kv(trimmed: &str) -> Option<(&str, &str)> {
    let (k, v) = trimmed.split_once(':')?;
    let key = k.trim();
    if key.is_empty() || key.starts_with('{') || key.contains('"') {
        return None;
    }
    Some((key, v.trim()))
}

fn serve_mcp_lines(
    mut reader: impl BufRead,
    mut writer: impl Write,
    session: &mut McpSession,
) -> std::io::Result<()> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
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
            let mut content_len: Option<usize> = None;
            if first_k.eq_ignore_ascii_case("content-length") {
                content_len = Some(first_v.parse::<usize>().map_err(|e| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("invalid Content-Length: {e}"),
                    )
                })?);
            }
            // Read remaining headers until blank `\r\n` / `\n` line.
            loop {
                let mut hdr = String::new();
                let hn = reader.read_line(&mut hdr)?;
                if hn == 0 || hdr.trim().is_empty() {
                    break;
                }
                if let Some((hk, hv)) = parse_header_kv(hdr.trim())
                    && hk.eq_ignore_ascii_case("content-length")
                {
                    content_len = Some(hv.parse::<usize>().map_err(|e| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            format!("invalid Content-Length: {e}"),
                        )
                    })?);
                }
            }
            let len = content_len.ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "missing Content-Length header in MCP frame",
                )
            })?;
            if len > MAX_MCP_FRAME_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("MCP Content-Length {len} exceeds {MAX_MCP_FRAME_BYTES} byte limit"),
                ));
            }
            let mut body = vec![0u8; len];
            reader.read_exact(&mut body)?;
            let val: Value = serde_json::from_slice(&body)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            if let Some(resp) = session.handle_rpc(&val) {
                let out_bytes = serde_json::to_vec(&resp)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
                write!(writer, "Content-Length: {}\r\n\r\n", out_bytes.len())?;
                writer.write_all(&out_bytes)?;
                writer.flush()?;
            }
            continue;
        }
        let req: Value = serde_json::from_str(trimmed)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        if let Some(resp) = session.handle_rpc(&req) {
            let encoded = serde_json::to_string(&resp)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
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
        assert_eq!(s.build_session_summary()["planned_shadow_count"], 1);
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
}
