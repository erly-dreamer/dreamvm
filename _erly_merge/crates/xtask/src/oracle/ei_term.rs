//! Ei-term oracle (erly-ei-term vs OTP ei_x_format_wo_ver)
//!
//! The probe is a tiny C harness (`oracles/ei-term/probe.c`) compiled
//! against the pinned OTP's `libei`. It drives the REAL
//! `ei_x_format_wo_ver` -- the exact function `erl_call` uses to parse
//! its `-a 'Mod Fun Args'` argument -- over each curated text snippet
//! and emits the resulting `ei_x_buff` bytes as hex, or "ERR" on a
//! scanner rejection.
//!
//! The Rust oracle test re-parses each snippet, decodes ei's bytes to a
//! `Term` (structural comparison; see the oracle test header for why
//! structural rather than byte-for-byte), and asserts equality.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use super::shared::{
    load_inputs, otp_release, render_body, run_probe, write_oracle_file, xtask_dir,
};

const EI_TERM_PROBE_REL: &str = "oracles/ei-term/probe.c";
const EI_TERM_INPUTS_REL: &str = "oracles/ei-term/inputs.toml";
const EI_TERM_ORACLE_REL: &str = "../erly-ei-term/tests/fixtures/ei_term_oracle.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EiTermInput {
    description: String,
    source: String,
}

#[derive(Serialize)]
struct EiTermEntry {
    description: String,
    source: String,
    /// Hex of the `ei_x_buff` bytes (no version prefix, as
    /// `ei_x_format_wo_ver` produces), or the literal `ERR` when the
    /// scanner rejected the input.
    result: String,
}

fn parse_ei_term_line(input: &EiTermInput, line: &str) -> Result<EiTermEntry, String> {
    let (echo, rest) = line
        .split_once('\t')
        .ok_or_else(|| format!("probe output line missing tab: {line:?}"))?;
    if echo != input.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            input.description, echo
        ));
    }
    Ok(EiTermEntry {
        description: input.description.clone(),
        source: input.source.clone(),
        result: rest.to_string(),
    })
}

/// Resolve the pinned OTP's `erl_interface` include and lib
/// directories from `code:root_dir()` via the mise-pinned `erl`.
fn resolve_ei_dirs() -> Result<(PathBuf, PathBuf), String> {
    let mut cmd = super::shared::mise_exec_for_canonical("erl")?;
    cmd.args([
        "-noshell",
        "-eval",
        "io:format(\"~s~n\", [code:root_dir()]), init:stop().",
    ]);
    let root = super::shared::run_command(&mut cmd, "erl code:root_dir()")?
        .trim()
        .to_string();
    let root = PathBuf::from(root);

    // erl_interface-<vsn>/{include,lib}. Pick the (single) erl_interface
    // directory under lib/.
    let lib_root = root.join("lib");
    let mut ei_dir: Option<PathBuf> = None;
    for entry in
        std::fs::read_dir(&lib_root).map_err(|e| format!("reading {}: {e}", lib_root.display()))?
    {
        let entry = entry.map_err(|e| format!("dir entry under {}: {e}", lib_root.display()))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("erl_interface-") {
            ei_dir = Some(entry.path());
            break;
        }
    }
    let ei_dir = ei_dir.ok_or_else(|| {
        format!(
            "no erl_interface-* directory under {} -- is OTP installed?",
            lib_root.display()
        )
    })?;

    let include = ei_dir.join("include");
    let lib = ei_dir.join("lib");
    if !include.join("ei.h").is_file() {
        return Err(format!("ei.h not found under {}", include.display()));
    }
    if !lib.join("libei.a").is_file() {
        return Err(format!("libei.a not found under {}", lib.display()));
    }
    Ok((include, lib))
}

/// Compile `probe.c` against the pinned OTP `libei` into `out_bin`.
fn compile_probe(
    probe_src: &Path,
    include: &Path,
    lib: &Path,
    out_bin: &Path,
) -> Result<(), String> {
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let libei = lib.join("libei.a");
    let mut cmd = Command::new(&cc);
    cmd.arg(format!("-I{}", include.display()))
        .arg(probe_src)
        .arg("-o")
        .arg(out_bin)
        .arg(libei);
    let out = cmd
        .output()
        .map_err(|e| format!("spawning {cc} to compile ei-term probe: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "compiling ei-term probe.c failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

/// Regenerate the erly-ei-term differential oracle by compiling and
/// driving `oracles/ei-term/probe.c` (real `libei`) over the curated
/// snippets in `oracles/ei-term/inputs.toml`.
///
/// Requires the mise-pinned OTP (for `libei` headers + archive) and a
/// C compiler (`cc`, or `$CC`). See ADR 0008.
pub fn gen_ei_term_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe_src = dir.join(EI_TERM_PROBE_REL);
    let output = dir.join(EI_TERM_ORACLE_REL);

    let inputs: Vec<EiTermInput> = load_inputs(&dir.join(EI_TERM_INPUTS_REL))?;

    let (include, lib) = resolve_ei_dirs()?;

    // Compile the probe into the OS temp dir.
    let out_bin = std::env::temp_dir().join("erly-ei-term-probe");
    compile_probe(&probe_src, &include, &lib, &out_bin)?;

    // The probe expects `<description>\t<source>` per line.
    let stdin_lines: Vec<String> = inputs
        .iter()
        .map(|i| format!("{}\t{}", i.description, i.source))
        .collect();

    let release = otp_release()?;

    let probe_cmd = Command::new(&out_bin);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<EiTermEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_ei_term_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# ei_term_oracle.toml -- committed differential oracle for erly-ei-term\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-ei-term-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/ei-term/probe.c (real libei)\n\
         # Inputs:      crates/xtask/oracles/ei-term/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- human-readable label for the input case\n\
         #   source       -- text fed to ei_x_format_wo_ver (erl_call's parser)\n\
         #   result       -- hex of the ei_x_buff bytes (no version prefix),\n\
         #                    or \"ERR\" when the ei scanner rejected the input\n\
         #\n\
         # The oracle test decodes the hex to a Term (erly-etf) and compares\n\
         # STRUCTURALLY with the parser's Term: ei encodes an integer list as\n\
         # LIST_EXT while erly-etf uses the term-equivalent STRING_EXT, and\n\
         # both decode to the identical Erlang term. ERR entries assert the\n\
         # parser returns Err.\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} ei-term oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::EiTermInput;

    #[test]
    fn ei_term_input_rejects_unknown_field() {
        let toml = "description = \"t\"\nsource = \"42\"\ntypo = 1\n";
        let result: Result<EiTermInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "EiTermInput must reject unknown field");
    }
}
