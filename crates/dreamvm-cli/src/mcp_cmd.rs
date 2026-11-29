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
//!    grants, and armed actor counts across context compactions.
//! 4. **Surface 4 (`dreamvm_incident_info` / `dreamvm_snapshot_query`):** Bounded
//!    `summary | section | full` evidence queries keeping end-to-end incident triage `<= 7` calls
//!    and `<= 32 KiB` cumulative payload.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::Args;
use dreamvm_core_actor::{DetachedTerm, FreezeScope};
use dreamvm_core_code::{CodeServer, beam_loader};
use dreamvm_core_exec::SimCluster;
use dreamvm_core_word::{AtomTable, RawWord};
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
        description: "Arm per-actor ShadowRing tail-call recording on a target process.",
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
    armed_shadow_targets: BTreeSet<String>,
}

impl McpSession {
    pub(crate) fn new(args: &McpArgs) -> Result<Self, String> {
        let dump = if let Some(ref p) = args.dump {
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
            dump_path: args.dump.clone(),
            dump,
            beam_paths: args.beam_paths.clone(),
            sections_already_read: BTreeSet::new(),
            pinned_findings: Vec::new(),
            armed_shadow_targets: BTreeSet::new(),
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
            "armed_shadow_count": self.armed_shadow_targets.len(),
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
                let inc_id = args
                    .get("incident_id")
                    .and_then(Value::as_u64)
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
                let int_args: Vec<i64> = args
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_i64).collect())
                    .unwrap_or_default();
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
                let inc_id = args.get("incident_id").and_then(Value::as_u64).unwrap_or(1);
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
                if self.pinned_findings.len() >= 64 {
                    self.pinned_findings.remove(0);
                }
                self.pinned_findings
                    .push(format!("incident #{inc_id}: {summary}"));
                let should_persist = self.allow_mutating && want_persist != Some(false);
                let mut persisted = false;
                if let Some(ref mut dump) = self.dump
                    && let Some(inc) = dump.incidents.iter_mut().find(|i| i.incident_id == inc_id)
                {
                    if inc.annotations.len() >= 64 {
                        inc.annotations.remove(0);
                    }
                    inc.annotations.push(
                        dreamvm_host_runtime::logging::crashdump::IncidentAnnotationEntry {
                            principal: principal.clone(),
                            summary: summary.clone(),
                            proposed_next_steps: next_steps.clone(),
                            timestamp_ns: 0,
                        },
                    );
                    if should_persist && let Some(ref p) = self.dump_path {
                        let mut bytes = Vec::new();
                        if write_crashdump(dump, &mut bytes).is_ok()
                            && std::fs::write(p, bytes).is_ok()
                        {
                            persisted = true;
                        }
                    }
                }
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
                self.armed_shadow_targets.insert(target.to_owned());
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
                let scope = match args
                    .get("scope")
                    .and_then(Value::as_str)
                    .unwrap_or("process")
                {
                    "tree" => FreezeScope::Tree,
                    "node" => FreezeScope::Node,
                    _ => FreezeScope::Process,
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
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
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
    for p in beam_paths {
        preload_sim_beams(&atoms, &mut cs, p);
    }
    let cs_arc = Arc::new(cs);
    let mut sim = SimCluster::with_code_and_atoms(2, seed, Arc::clone(&cs_arc), Arc::clone(&atoms));
    let det_args: Vec<DetachedTerm> = int_args
        .iter()
        .map(|&v| DetachedTerm::immediate(RawWord::small(v)))
        .collect();
    let root_pid = sim.spawn_beam_mfa(mod_name, fun_name, &det_args);
    let turns = sim.run_until_quiescent(1_000, 20_000);
    let outcome = sim
        .completed_record(root_pid)
        .map(|r| {
            if r.uncaught_exception.is_some() {
                format!("crashed:{:?}", r.exit_reason)
            } else {
                format!("completed:{:?}", r.normal_return)
            }
        })
        .unwrap_or_else(|| String::from("quiescent_waiting"));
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

fn preload_sim_beams(atoms: &AtomTable, cs: &mut CodeServer, path: &Path) {
    if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("beam") {
        if let Ok(bytes) = std::fs::read(path)
            && let Ok(m) = beam_loader::load_beam_module(&bytes, atoms)
        {
            let _ = cs.register_module(m);
        }
    } else if let Ok(rd) = std::fs::read_dir(path) {
        for entry in rd.flatten() {
            let ep = entry.path();
            if ep.extension().and_then(|s| s.to_str()) == Some("beam")
                && let Ok(bytes) = std::fs::read(&ep)
                && let Ok(m) = beam_loader::load_beam_module(&bytes, atoms)
            {
                let _ = cs.register_module(m);
            }
        }
    }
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
