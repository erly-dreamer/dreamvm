//! code oracle (erly-code BIF decoders vs the real OTP `code` module)
//!
//! The probe (`oracles/code/probe.erl`) starts one real OTP peer node via
//! the `peer` module. The peer has all kernel/stdlib modules loaded at boot.
//! Ephemeral modules (`oracle_eph`, `oracle_eph2`, `oracle_lb`) are compiled
//! and loaded on the peer before the purge/soft_purge/load_binary/delete
//! scenarios run. `oracle_lb` is loaded via the RPC path (not `peer:call`)
//! so the `load_binary_loaded` scenario captures the real wire reply.
//!
//! For each scenario the probe:
//!
//!   1. Invokes the declared BIF via `rpc:call(PeerNode, ...)`, capturing
//!      the raw reply with its exception-wrapping intact.
//!   2. Emits one TSV line:
//!      `<description>\t<reply_hex>`
//!
//! The Rust oracle test (`crates/erly-code/tests/oracle.rs`) decodes the
//! captured `reply_hex` bytes with erly-etf, feeds them through the matching
//! `parse_*_reply` decoder, and asserts typed results against the scenario's
//! declared inputs.
//!
//! Scenarios cover:
//!   - `all_loaded`        -> `Vec<ModuleEntry>` non-empty
//!   - `which_present`     -> `Some(ModuleSource::File(...))`
//!   - `which_absent`      -> `None` (non_existing atom)
//!   - `which_preloaded`   -> `Some(ModuleSource::Preloaded)`
//!   - `module_status_loaded`     -> `ModuleStatus::Loaded`
//!   - `module_status_not_loaded` -> `ModuleStatus::NotLoaded`
//!   - `get_path`          -> `Vec<String>` non-empty
//!   - `get_mode`          -> `CodeMode::Interactive`
//!   - `get_object_code`   -> object bytes or `None`
//!   - `atomic_load`       -> loaded or per-module failures
//!   - `get_doc`           -> typed error outcomes
//!   - `modified_modules`  -> module atom list
//!   - `get_debug_info`    -> `DebugInfo::None`
//!   - `module_md5`        -> 16-byte digest
//!   - `get_chunk`         -> bytes or `None`
//!   - `purge_no_kill`     -> `PurgeResult { did_kill: false }`
//!   - `soft_purge_purged` -> `SoftPurgeResult::Purged`
//!   - `load_binary_loaded` -> `LoadOutcome::Loaded`
//!   - `load_file_nofile`   -> `LoadOutcome::Failed(NoFile)`
//!   - `load_abs_nofile`    -> `LoadOutcome::Failed(NoFile)`
//!   - `ensure_loaded_already` -> `LoadOutcome::Loaded`
//!   - `ensure_loaded_nofile`  -> `LoadOutcome::Failed(NoFile)`
//!   - `ensure_modules_loaded_ok` -> `EnsureModulesLoadedOutcome::AllLoaded`
//!   - `delete_true`        -> `DeleteResult { deleted: true }`
//!   - `add_path_added`         -> `AddPathOutcome::Added`
//!   - `add_path_bad_directory` -> `AddPathOutcome::BadDirectory`
//!   - `del_path_not_found`     -> `DelPathOutcome::NotFound`
//!   - `del_path_deleted`       -> `DelPathOutcome::Deleted`
//!   - `replace_path_added`         -> `ReplacePathOutcome::Replaced`
//!   - `replace_path_bad_directory` -> `ReplacePathOutcome::BadDirectory`
//!   - `set_path_set`       -> `SetPathOutcome::Set`
//!
//! The five code-path-mutating scenarios above run in a fixed dependency
//! order (see probe.erl); do not reorder them relative to each other.
//!

use serde::{Deserialize, Serialize};

use super::shared::{load_inputs, mise_exec, render_body, run_probe, write_oracle_file, xtask_dir};

const PROBE_REL: &str = "oracles/code/probe.erl";
const INPUTS_REL: &str = "oracles/code/inputs.toml";
const ORACLE_REL: &str = "../erly-code/tests/fixtures/code_oracle.toml";

/// One curated code scenario.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CodeInput {
    /// Human-readable scenario label, echoed back by the probe.
    description: String,
    /// BIF to call (see probe.erl for the full list).
    bif: String,
    /// Call arg or `-` when unused.
    call_arg: String,
}

/// One committed oracle entry.
#[derive(Serialize, Deserialize)]
struct CodeEntry {
    /// Human-readable scenario label.
    description: String,
    /// The BIF that was called (mirrors input, for provenance).
    bif: String,
    /// The call_arg passed (for provenance and test reconstruction).
    call_arg: String,
    /// `term_to_binary` hex of the raw `rpc:call` reply.
    reply_hex: String,
}

fn input_to_tsv(input: &CodeInput) -> String {
    format!("{}\t{}\t{}", input.description, input.bif, input.call_arg)
}

fn parse_line(input: &CodeInput, line: &str) -> Result<CodeEntry, String> {
    let parts: Vec<&str> = line.splitn(2, '\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "malformed probe output for {:?}: expected 2 tab-separated fields, \
             got {}: {line:?}",
            input.description,
            parts.len()
        ));
    }
    if parts[0] != input.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            input.description, parts[0]
        ));
    }
    Ok(CodeEntry {
        description: input.description.clone(),
        bif: input.bif.clone(),
        call_arg: input.call_arg.clone(),
        reply_hex: parts[1].to_string(),
    })
}

/// Regenerate the erly-code differential oracle by driving
/// `oracles/code/probe.erl` against the pinned OTP via `mise exec`.
///
/// Requires the `mise.toml`-pinned OTP installed (`mise install`), a
/// reachable `epmd` (the probe launches a daemon), and the `peer` module
/// (available since OTP 25).
pub fn gen_code_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(PROBE_REL);
    let output = dir.join(ORACLE_REL);

    let inputs: Vec<CodeInput> = load_inputs(&dir.join(INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(input_to_tsv).collect();

    let matrix = crate::otp_matrix::load()?;
    let vsn = matrix.canonical.erlang.clone();

    let mut probe_cmd = mise_exec(&vsn, "escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<CodeEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# code_oracle.toml -- committed differential oracle for\n\
         # erly-code's BIF decoders (all_loaded, which, module_status,\n\
         # get_path, get_mode, get_object_code, atomic_load, get_doc,\n\
         # modified_modules, get_debug_info, module_md5, get_chunk, purge,\n\
         # soft_purge, load_binary, load_file, load_abs, ensure_loaded,\n\
         # ensure_modules_loaded, delete, add_pathz, del_path,\n\
         # replace_path, set_path).\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-code-oracle\n\
         #\n\
         # OTP (mise-pinned canonical): {vsn}\n\
         # Probe:   crates/xtask/oracles/code/probe.erl\n\
         # Inputs:  crates/xtask/oracles/code/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- scenario label\n\
         #   bif          -- BIF called\n\
         #   call_arg     -- call arg or '-'\n\
         #   reply_hex    -- term_to_binary hex of the raw rpc:call reply\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} code oracle entries to {} (OTP {vsn})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::CodeInput;

    #[test]
    fn code_input_rejects_unknown_field() {
        let toml = "description = \"t\"\n\
                    bif = \"all_loaded\"\n\
                    call_arg = \"-\"\n\
                    typo = 1\n";
        let result: Result<CodeInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "CodeInput must reject unknown field");
    }
}
