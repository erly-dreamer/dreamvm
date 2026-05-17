//! HCR-safety fixtures (rizer-hcr-safety BEAM-pair corpus)
//!
//! Each fixture pair consists of two .beam files compiled from source files
//! under `oracles/hcr-safety/`. The v1 and v2 sources define the same
//! module name; `erlc +debug_info` is invoked for each. v2 sources are
//! copied to a temp directory under the module name before compilation so
//! that erlc does not complain about filename/module mismatches.
//!
//! Output .beam files land in
//! `crates/rizer-hcr-safety/tests/fixtures/<pair-name>/`.
//! A manifest TOML (`manifest.toml`) alongside records provenance.

use std::fs;
use std::path::Path;
use std::process::Command;

use super::shared::{otp_release, xtask_dir};

/// Fixture pair descriptor.
struct HcrSafetyPair {
    /// Short name used as the fixtures subdirectory.
    name: &'static str,
    /// Module name (erlang atom).
    module: &'static str,
    /// Path to the v1 source file, relative to the oracles dir.
    v1_src: &'static str,
    /// Path to the v2 source file, relative to the oracles dir.
    v2_src: &'static str,
}

// These paths are relative to xtask CARGO_MANIFEST_DIR (the xtask crate dir).
const HCR_SAFETY_PAIRS: &[HcrSafetyPair] = &[
    HcrSafetyPair {
        name: "safe-recompile",
        module: "safe_recompile_v1",
        v1_src: "oracles/hcr-safety/safe_recompile_v1.erl",
        v2_src: "oracles/hcr-safety/safe_recompile_v1.erl",
    },
    HcrSafetyPair {
        name: "export-removed",
        module: "export_removed_v1",
        v1_src: "oracles/hcr-safety/export_removed_v1.erl",
        v2_src: "oracles/hcr-safety/export_removed_v2.erl",
    },
    HcrSafetyPair {
        name: "spec-narrowed",
        module: "spec_narrowed_v1",
        v1_src: "oracles/hcr-safety/spec_narrowed_v1.erl",
        v2_src: "oracles/hcr-safety/spec_narrowed_v2.erl",
    },
    HcrSafetyPair {
        name: "gen-server-state-shape",
        module: "gen_server_state_shape_v1",
        v1_src: "oracles/hcr-safety/gen_server_state_shape_v1.erl",
        v2_src: "oracles/hcr-safety/gen_server_state_shape_v2.erl",
    },
    HcrSafetyPair {
        name: "callback-added",
        module: "callback_added_v1",
        v1_src: "oracles/hcr-safety/callback_added_v1.erl",
        v2_src: "oracles/hcr-safety/callback_added_v2.erl",
    },
];

/// Compile one Erlang source file with `+debug_info` and return the
/// resulting .beam bytes.
///
/// The source is compiled in a temporary directory to avoid polluting the
/// workspace. For v2 sources whose file name differs from the module name,
/// the source is first copied to a temp file named `<module>.erl`.
fn compile_beam(src_path: &Path, module: &str) -> Result<Vec<u8>, String> {
    let tmp_dir = std::env::temp_dir().join(format!("rizer-hcr-safety-{module}"));
    fs::create_dir_all(&tmp_dir)
        .map_err(|e| format!("creating tmp dir {}: {e}", tmp_dir.display()))?;

    let module_erl = tmp_dir.join(format!("{module}.erl"));
    fs::copy(src_path, &module_erl).map_err(|e| {
        format!(
            "copying {} to {}: {e}",
            src_path.display(),
            module_erl.display()
        )
    })?;

    let module_erl_str = module_erl
        .to_str()
        .ok_or_else(|| format!("non-UTF-8 module path: {}", module_erl.display()))?;
    let status = Command::new("erlc")
        .args(["+debug_info", module_erl_str])
        .current_dir(&tmp_dir)
        .status()
        .map_err(|e| format!("spawning erlc: {e}"))?;

    if !status.success() {
        return Err(format!(
            "erlc +debug_info {} failed (exit {})",
            src_path.display(),
            status.code().unwrap_or(-1)
        ));
    }

    let beam_path = tmp_dir.join(format!("{module}.beam"));
    fs::read(&beam_path).map_err(|e| format!("reading {}: {e}", beam_path.display()))
}

/// Regenerate the rizer-hcr-safety BEAM-pair fixture corpus by compiling
/// the Erlang source files under `oracles/hcr-safety/`.
///
/// Requires OTP (`erlc`) on `PATH` (pinned via `mise.toml`).
pub fn gen_hcr_safety_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_root = workspace_root.join("crates/rizer-hcr-safety/tests/fixtures");

    let release = otp_release()?;

    let mut count = 0usize;
    for pair in HCR_SAFETY_PAIRS {
        let pair_dir = fixtures_root.join(pair.name);
        fs::create_dir_all(&pair_dir)
            .map_err(|e| format!("creating {}: {e}", pair_dir.display()))?;

        // v1_src / v2_src are relative to the xtask crate dir, not workspace root.
        let v1_src = xtask_dir.join(pair.v1_src);
        let v2_src = xtask_dir.join(pair.v2_src);

        let v1_bytes = compile_beam(&v1_src, pair.module)
            .map_err(|e| format!("compiling v1 for {}: {e}", pair.name))?;
        let v2_bytes = compile_beam(&v2_src, pair.module)
            .map_err(|e| format!("compiling v2 for {}: {e}", pair.name))?;

        let v1_path = pair_dir.join("v1.beam");
        let v2_path = pair_dir.join("v2.beam");
        fs::write(&v1_path, &v1_bytes)
            .map_err(|e| format!("writing {}: {e}", v1_path.display()))?;
        fs::write(&v2_path, &v2_bytes)
            .map_err(|e| format!("writing {}: {e}", v2_path.display()))?;

        // Write manifest alongside.
        let manifest = format!(
            "# HCR-safety fixture manifest\n\
             #\n\
             # DO NOT HAND-EDIT. Regenerate with:\n\
             #   cargo xtask gen-hcr-safety-fixtures\n\
             #\n\
             name = \"{name}\"\n\
             module = \"{module}\"\n\
             otp_release = \"{release}\"\n\
             v1_src = \"{v1_src}\"\n\
             v2_src = \"{v2_src}\"\n",
            name = pair.name,
            module = pair.module,
            v1_src = pair.v1_src,
            v2_src = pair.v2_src,
        );
        let manifest_path = pair_dir.join("manifest.toml");
        fs::write(&manifest_path, manifest)
            .map_err(|e| format!("writing {}: {e}", manifest_path.display()))?;

        count += 1;
    }

    eprintln!(
        "wrote {count} hcr-safety fixture pairs to {} (OTP {release})",
        fixtures_root.display()
    );
    Ok(())
}
