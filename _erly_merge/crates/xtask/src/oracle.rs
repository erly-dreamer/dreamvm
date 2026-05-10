//! Oracle generation: drives canonical implementations against
//! curated input sets and writes the committed oracle files.
//!
//! See ADR 0008 for the discipline. Per-language probe sources
//! (`oracles/<crate>/probe.erl`, `probe.exs`, etc.) and curated
//! input lists (`oracles/<crate>/inputs.toml`) live alongside this
//! module so each language's logic stays in its own file.
//!
//! ## Structure
//!
//! Three things are genuinely shared across every oracle:
//! generic input-TOML loading, probe-process orchestration
//! (spawn + pipe stdin + collect stdout + check exit), and
//! oracle-file writing (provenance header + serde TOML body +
//! mkdir + write). Those live in the helpers section. Each
//! oracle then has its own input schema, output schema,
//! per-line parser, and provenance text -- the bits that genuinely
//! differ. When the fourth oracle lands, splitting this file into
//! `oracle/atom.rs`, `oracle/elixir_module.rs`, `oracle/etf.rs`
//! plus a thin `oracle/mod.rs` is the natural next step.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

// ===========================================================================
// Shared helpers
// ===========================================================================

fn xtask_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Deserialize a `[[input]]`-array TOML into a typed vector.
fn load_inputs<T>(path: &Path) -> Result<Vec<T>, String>
where
    T: serde::de::DeserializeOwned,
{
    #[derive(Deserialize)]
    struct File<T> {
        input: Vec<T>,
    }

    let text = fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let parsed: File<T> =
        toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display()))?;
    if parsed.input.is_empty() {
        return Err(format!(
            "no inputs declared in {}; refusing to write empty oracle",
            path.display()
        ));
    }
    Ok(parsed.input)
}

/// Run a configured `Command` and return its stdout as a String,
/// bailing out cleanly on non-zero exit or non-UTF-8 output.
fn run_command(cmd: &mut Command, what: &str) -> Result<String, String> {
    let out = cmd.output().map_err(|e| format!("spawning {what}: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("{what} exited non-zero: {}", stderr.trim()));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("{what} output not UTF-8: {e}"))
}

/// Spawn a probe process, write each line to its stdin, and collect
/// its stdout. The probe must produce one stdout line per stdin line
/// (excluding empty lines).
fn run_probe(mut cmd: Command, stdin_lines: &[String]) -> Result<Vec<String>, String> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| format!("spawning probe: {e}"))?;

    {
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| "probe stdin not piped".to_string())?;
        for line in stdin_lines {
            writeln!(stdin, "{line}").map_err(|e| format!("writing to probe stdin: {e}"))?;
        }
    }

    let out = child
        .wait_with_output()
        .map_err(|e| format!("waiting for probe: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("probe exited non-zero: {}", stderr.trim()));
    }

    let stdout =
        String::from_utf8(out.stdout).map_err(|e| format!("probe output not UTF-8: {e}"))?;
    let lines: Vec<String> = stdout
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.to_string())
        .collect();
    if lines.len() != stdin_lines.len() {
        return Err(format!(
            "expected {} probe output lines, got {} -- stderr was: {}",
            stdin_lines.len(),
            lines.len(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(lines)
}

/// Render a vector of serializable entries as a TOML body in the
/// `[[entry]]` array shape. Struct field order is preserved by
/// going through serde's struct serializer rather than through a
/// `toml::Value` (Tables alphabetise on the way through).
fn render_body<T: Serialize>(entries: Vec<T>) -> Result<String, String> {
    #[derive(Serialize)]
    struct Wrap<T> {
        entry: Vec<T>,
    }
    toml::to_string(&Wrap { entry: entries }).map_err(|e| format!("rendering oracle TOML: {e}"))
}

/// Write a provenance header followed by the rendered TOML body.
fn write_oracle_file(path: &Path, header: &str, body: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    let mut content = String::with_capacity(header.len() + body.len() + 1);
    content.push_str(header);
    content.push('\n');
    content.push_str(body);
    fs::write(path, content).map_err(|e| format!("writing {}: {e}", path.display()))?;
    Ok(())
}

/// Spawn a probe process, write the full `stdin_blob` at once, and
/// collect its stdout. Expects exactly `expected_count` non-empty
/// output lines. Used by the erl-ast oracle where each stdin "item"
/// is a multi-line block rather than a single line.
fn run_probe_blob(
    mut cmd: Command,
    stdin_blob: &str,
    expected_count: usize,
) -> Result<Vec<String>, String> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| format!("spawning probe: {e}"))?;

    {
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| "probe stdin not piped".to_string())?;
        stdin
            .write_all(stdin_blob.as_bytes())
            .map_err(|e| format!("writing to probe stdin: {e}"))?;
    }

    let out = child
        .wait_with_output()
        .map_err(|e| format!("waiting for probe: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("probe exited non-zero: {}", stderr.trim()));
    }

    let stdout =
        String::from_utf8(out.stdout).map_err(|e| format!("probe output not UTF-8: {e}"))?;
    let lines: Vec<String> = stdout
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.to_string())
        .collect();
    if lines.len() != expected_count {
        return Err(format!(
            "expected {expected_count} probe output lines, got {} -- stderr was: {}",
            lines.len(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(lines)
}

// ===========================================================================
// Atom oracle (rizer-symbols::Atom vs OTP binary_to_atom/2)
// ===========================================================================

const ATOM_PROBE_REL: &str = "oracles/atom/probe.erl";
const ATOM_INPUTS_REL: &str = "oracles/atom/inputs.toml";
const ATOM_ORACLE_REL: &str = "../rizer-symbols/tests/fixtures/atom_oracle.toml";

#[derive(Debug, Deserialize)]
struct AtomInput {
    description: String,
    encoding: String,
    hex_input: Option<String>,
    repeat_unit: Option<String>,
    repeat_count: Option<usize>,
}

impl AtomInput {
    fn hex_bytes(&self) -> Result<String, String> {
        match (&self.hex_input, &self.repeat_unit, self.repeat_count) {
            (Some(direct), None, None) => Ok(direct.to_uppercase()),
            (None, Some(unit), Some(n)) => Ok(unit.to_uppercase().repeat(n)),
            _ => Err(format!(
                "input {:?}: must declare either `hex_input` or `repeat_unit + repeat_count`",
                self.description
            )),
        }
    }
}

#[derive(Serialize)]
struct AtomEntry {
    description: String,
    input_hex: String,
    encoding: String,
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

fn parse_atom_line(input: &AtomInput, hex: &str, line: &str) -> Result<AtomEntry, String> {
    let parts: Vec<&str> = line.splitn(3, '\t').collect();
    if parts.len() != 3 {
        return Err(format!("malformed probe line: {line:?}"));
    }
    if parts[0] != hex || parts[1] != input.encoding {
        return Err(format!(
            "probe output mismatch for {:?}: got {}/{}, expected {hex}/{}",
            input.description, parts[0], parts[1], input.encoding,
        ));
    }
    let (outcome, output_hex, reason) = if let Some(h) = parts[2].strip_prefix("ok:") {
        ("ok", Some(h.to_string()), None)
    } else if let Some(r) = parts[2].strip_prefix("error:") {
        ("error", None, Some(r.to_string()))
    } else {
        return Err(format!(
            "expected `ok:` or `error:` prefix in {:?}",
            parts[2]
        ));
    };
    Ok(AtomEntry {
        description: input.description.clone(),
        input_hex: hex.to_string(),
        encoding: input.encoding.clone(),
        outcome,
        output_hex,
        reason,
    })
}

fn otp_release() -> Result<String, String> {
    let mut cmd = Command::new("erl");
    cmd.args([
        "-noshell",
        "-eval",
        "io:format(\"~s~n\", [erlang:system_info(otp_release)]), init:stop().",
    ]);
    Ok(run_command(&mut cmd, "erl")?.trim().to_string())
}

pub fn gen_atom_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(ATOM_PROBE_REL);
    let output = dir.join(ATOM_ORACLE_REL);

    let inputs: Vec<AtomInput> = load_inputs(&dir.join(ATOM_INPUTS_REL))?;
    let hexes: Vec<String> = inputs
        .iter()
        .map(|i| i.hex_bytes())
        .collect::<Result<_, _>>()?;
    let stdin_lines: Vec<String> = inputs
        .iter()
        .zip(&hexes)
        .map(|(i, h)| format!("{h}\t{}", i.encoding))
        .collect();

    let release = otp_release()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let mut entries: Vec<AtomEntry> = inputs
        .iter()
        .zip(&hexes)
        .zip(&lines)
        .map(|((input, hex), line)| parse_atom_line(input, hex, line))
        .collect::<Result<_, _>>()?;
    entries.sort_by(|a, b| a.description.cmp(&b.description));

    let header = format!(
        "# atom_oracle.toml -- committed differential oracle for rizer_symbols::Atom\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-atom-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/atom/probe.erl\n\
         # Inputs:      crates/xtask/oracles/atom/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description -- human-readable label for the input case\n\
         #   input_hex   -- raw bytes fed to binary_to_atom/2, hex-encoded\n\
         #   encoding    -- \"utf8\" or \"latin1\"\n\
         #   outcome     -- \"ok\" or \"error\"\n\
         #   output_hex  -- (ok) atom_to_binary(atom, utf8), hex-encoded\n\
         #   reason      -- (error) the error class: badarg | system_limit\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {} oracle entries to {} (OTP {release})",
        count,
        output.display()
    );
    Ok(())
}

// ===========================================================================
// Elixir-module oracle (rizer-symbols cross-language conversions vs
// Elixir Module.concat)
// ===========================================================================

const ELIXIR_PROBE_REL: &str = "oracles/elixir-module/probe.exs";
const ELIXIR_INPUTS_REL: &str = "oracles/elixir-module/inputs.toml";
const ELIXIR_ORACLE_REL: &str = "../rizer-symbols/tests/fixtures/elixir_module_oracle.toml";

#[derive(Debug, Deserialize)]
struct ElixirInput {
    description: String,
    module: String,
}

#[derive(Serialize)]
struct ElixirEntry {
    description: String,
    module: String,
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    beam_atom: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

fn parse_elixir_line(input: &ElixirInput, line: &str) -> Result<ElixirEntry, String> {
    let (echo, rest) = line
        .split_once('\t')
        .ok_or_else(|| format!("probe output line missing tab: {line:?}"))?;
    if echo != input.module {
        return Err(format!(
            "probe output mismatch for {:?}: got input echo {echo:?}, expected {:?}",
            input.description, input.module
        ));
    }
    let (outcome, beam_atom, reason) = if let Some(a) = rest.strip_prefix("ok:") {
        ("ok", Some(a.to_string()), None)
    } else if let Some(r) = rest.strip_prefix("error:") {
        ("error", None, Some(r.to_string()))
    } else {
        return Err(format!(
            "expected `ok:` or `error:` prefix in {rest:?} for {:?}",
            input.description
        ));
    };
    Ok(ElixirEntry {
        description: input.description.clone(),
        module: input.module.clone(),
        outcome,
        beam_atom,
        reason,
    })
}

fn elixir_version() -> Result<String, String> {
    let mut cmd = Command::new("elixir");
    cmd.args(["--version"]);
    let stdout = run_command(&mut cmd, "elixir --version")?;
    for line in stdout.lines() {
        if line.starts_with("Elixir ") {
            return Ok(line.trim().to_string());
        }
    }
    Ok(stdout.trim().to_string())
}

pub fn gen_elixir_module_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(ELIXIR_PROBE_REL);
    let output = dir.join(ELIXIR_ORACLE_REL);

    let inputs: Vec<ElixirInput> = load_inputs(&dir.join(ELIXIR_INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(|i| i.module.clone()).collect();

    let elixir_ver = elixir_version()?;

    let mut probe_cmd = Command::new("elixir");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let mut entries: Vec<ElixirEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_elixir_line(input, line))
        .collect::<Result<_, _>>()?;
    entries.sort_by(|a, b| a.description.cmp(&b.description));

    let header = format!(
        "# elixir_module_oracle.toml -- committed differential oracle for\n\
         # rizer_symbols Elixir-module conversions.\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-elixir-module-oracle\n\
         #\n\
         # {elixir_ver}\n\
         # Probe:   crates/xtask/oracles/elixir-module/probe.exs\n\
         # Inputs:  crates/xtask/oracles/elixir-module/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description -- human-readable label for the input case\n\
         #   module      -- dotted Elixir module name as written in source\n\
         #   outcome     -- \"ok\" or \"error\"\n\
         #   beam_atom   -- (ok) the canonical BEAM atom string from Atom.to_string(Module.concat(parts))\n\
         #   reason      -- (error) the exception message from Module.concat\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {} oracle entries to {} ({elixir_ver})",
        count,
        output.display()
    );
    Ok(())
}

// ===========================================================================
// ETF oracle (rizer-etf vs OTP term_to_binary/1)
// ===========================================================================

const ETF_PROBE_REL: &str = "oracles/etf/probe.erl";
const ETF_INPUTS_REL: &str = "oracles/etf/inputs.toml";
const ETF_ORACLE_REL: &str = "../rizer-etf/tests/fixtures/etf_oracle.toml";

#[derive(Debug, Deserialize)]
struct EtfInput {
    description: String,
    source: String,
}

#[derive(Serialize)]
struct EtfEntry {
    description: String,
    source: String,
    encoded_hex: String,
}

fn parse_etf_line(input: &EtfInput, line: &str) -> Result<EtfEntry, String> {
    let (echo, encoded_hex) = line
        .split_once('\t')
        .ok_or_else(|| format!("probe output line missing tab: {line:?}"))?;
    if echo != input.source {
        return Err(format!(
            "probe output mismatch for {:?}: got source echo {echo:?}, expected {:?}",
            input.description, input.source
        ));
    }
    if encoded_hex.starts_with("scan_error:") || encoded_hex.starts_with("parse_error:") {
        return Err(format!(
            "probe returned error for {:?} ({:?}): {encoded_hex}",
            input.description, input.source
        ));
    }
    Ok(EtfEntry {
        description: input.description.clone(),
        source: input.source.clone(),
        encoded_hex: encoded_hex.to_string(),
    })
}

pub fn gen_etf_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(ETF_PROBE_REL);
    let output = dir.join(ETF_ORACLE_REL);

    let inputs: Vec<EtfInput> = load_inputs(&dir.join(ETF_INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(|i| i.source.clone()).collect();

    let release = otp_release()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<EtfEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_etf_line(input, line))
        .collect::<Result<_, _>>()?;
    // Note: ETF oracle preserves input order (no sort) so entries
    // line up with the curated input progression in inputs.toml.

    let header = format!(
        "# etf_oracle.toml -- committed differential oracle for rizer-etf\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-etf-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/etf/probe.erl\n\
         # Inputs:      crates/xtask/oracles/etf/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- human-readable label for the term being encoded\n\
         #   source       -- Erlang source text fed to erl_scan + erl_parse + term_to_binary/1\n\
         #   encoded_hex  -- hex-encoded bytes from term_to_binary/1 (includes 131 prefix)\n\
         #\n\
         # NOTE: Pid, Port, and Reference are absent -- they involve runtime\n\
         # state not expressible in stable source. Covered by decode unit tests\n\
         # and round-trip property tests.\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {} oracle entries to {} (OTP {release})",
        count,
        output.display()
    );
    Ok(())
}

// ===========================================================================
// BeamFormat oracle (rizer-beam-format structural decoders vs beam_lib)
// ===========================================================================

const BEAM_FORMAT_PROBE_REL: &str = "oracles/beam-format/probe.erl";
const BEAM_FORMAT_INPUTS_REL: &str = "oracles/beam-format/inputs.toml";
const BEAM_FORMAT_ORACLE_REL: &str = "../rizer-beam-format/tests/fixtures/beam_oracle.toml";

#[derive(Debug, Deserialize)]
struct BeamFormatInput {
    description: String,
    path: String,
}

#[derive(Serialize, Deserialize)]
struct BeamFormatEntry {
    description: String,
    path: String,
    digest_hex: String,
}

pub fn gen_beam_format_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    // Workspace root is one level above the xtask crate directory.
    let workspace_root = dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let probe = dir.join(BEAM_FORMAT_PROBE_REL);
    let output = dir.join(BEAM_FORMAT_ORACLE_REL);

    let inputs: Vec<BeamFormatInput> = load_inputs(&dir.join(BEAM_FORMAT_INPUTS_REL))?;

    // The probe expects absolute paths, one per stdin line.
    let stdin_lines: Vec<String> = inputs
        .iter()
        .map(|i| {
            workspace_root
                .join(&i.path)
                .to_str()
                .ok_or_else(|| format!("non-UTF-8 path for {:?}", i.description))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let release = otp_release()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<BeamFormatEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, digest_hex)| BeamFormatEntry {
            description: input.description.clone(),
            path: input.path.clone(),
            digest_hex: digest_hex.clone(),
        })
        .collect();

    let header = format!(
        "# beam_oracle.toml -- committed differential oracle for rizer-beam-format\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-beam-format-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/beam-format/probe.erl\n\
         # Inputs:      crates/xtask/oracles/beam-format/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description -- human-readable label for the fixture\n\
         #   path        -- workspace-relative path to the .beam fixture\n\
         #   digest_hex  -- hex-encoded ETF from beam_lib:chunks/2 structural digest\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {} oracle entries to {} (OTP {release})",
        count,
        output.display()
    );
    Ok(())
}

// ===========================================================================
// Cookie oracle (rizer-cookie::read_from_path vs OTP auth.erl)
// ===========================================================================
//
// Cookie validation is filesystem-shaped: permissions live on the inode,
// not in the content. The xtask creates a temp file per input with the
// declared content_hex + mode, passes the resulting paths to the probe,
// and collects one outcome verdict per file.

const COOKIE_PROBE_REL: &str = "oracles/cookie/probe.erl";
const COOKIE_INPUTS_REL: &str = "oracles/cookie/inputs.toml";
const COOKIE_ORACLE_REL: &str = "../rizer-cookie/tests/fixtures/cookie_oracle.toml";

#[derive(Debug, Deserialize)]
struct CookieInput {
    description: String,
    content_hex: String,
    /// File mode as a Unix permission triple (octal-as-decimal, e.g.
    /// 384 == 0o600). TOML has no native octal literal so we keep
    /// the decimal form.
    mode: u32,
}

#[derive(Serialize, Deserialize)]
struct CookieEntry {
    description: String,
    content_hex: String,
    mode: u32,
    /// Verdict from the OTP probe: one of `ok`, `not_regular_file`,
    /// `bad_perms`, `empty`, `bad_chars`, `io`.
    outcome: &'static str,
    /// For `ok` outcomes, the validated body bytes (hex). Absent
    /// otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    body_hex: Option<String>,
    /// For non-`ok` outcomes, the verdict's parameter (e.g. the
    /// non-regular-file type name, the IO reason atom). Absent for
    /// outcomes without a parameter (`bad_perms`, `empty`, `bad_chars`).
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

fn cookie_hex_decode(s: &str) -> Result<Vec<u8>, String> {
    if !s.len().is_multiple_of(2) {
        return Err(format!("hex string has odd length: {s:?}"));
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    for i in (0..bytes.len()).step_by(2) {
        let hi = (bytes[i] as char)
            .to_digit(16)
            .ok_or_else(|| format!("non-hex char {:?}", bytes[i] as char))?;
        let lo = (bytes[i + 1] as char)
            .to_digit(16)
            .ok_or_else(|| format!("non-hex char {:?}", bytes[i + 1] as char))?;
        out.push(((hi << 4) | lo) as u8);
    }
    Ok(out)
}

#[allow(clippy::type_complexity)]
fn parse_cookie_outcome(
    line: &str,
) -> Result<(&'static str, Option<String>, Option<String>), String> {
    if let Some(hex) = line.strip_prefix("ok:") {
        Ok(("ok", Some(hex.to_string()), None))
    } else if let Some(detail) = line.strip_prefix("error:not_regular_file:") {
        Ok(("not_regular_file", None, Some(detail.to_string())))
    } else if line == "error:bad_perms" {
        Ok(("bad_perms", None, None))
    } else if line == "error:empty" {
        Ok(("empty", None, None))
    } else if line == "error:bad_chars" {
        Ok(("bad_chars", None, None))
    } else if let Some(detail) = line.strip_prefix("error:io:") {
        Ok(("io", None, Some(detail.to_string())))
    } else {
        Err(format!("unrecognised probe outcome line: {line:?}"))
    }
}

pub fn gen_cookie_oracle() -> Result<(), String> {
    use std::io::Write as _;

    let dir = xtask_dir();
    let probe = dir.join(COOKIE_PROBE_REL);
    let output = dir.join(COOKIE_ORACLE_REL);
    let inputs: Vec<CookieInput> = load_inputs(&dir.join(COOKIE_INPUTS_REL))?;

    // Stage each input into a temp file with the declared mode. We
    // create a single temp dir for the whole run and place inputs as
    // `cookie_<index>` -- ordering is preserved through the rest of
    // the pipeline.
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let mut paths: Vec<PathBuf> = Vec::with_capacity(inputs.len());
    for (i, input) in inputs.iter().enumerate() {
        let bytes = cookie_hex_decode(&input.content_hex)
            .map_err(|e| format!("input {:?}: {e}", input.description))?;
        let path = tmpdir.path().join(format!("cookie_{i:03}"));
        {
            let mut f = fs::File::create(&path)
                .map_err(|e| format!("create temp cookie {:?}: {e}", path))?;
            f.write_all(&bytes)
                .map_err(|e| format!("write temp cookie {:?}: {e}", path))?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(input.mode))
                .map_err(|e| format!("set mode on {:?}: {e}", path))?;
        }
        paths.push(path);
    }

    let stdin_lines: Vec<String> = paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {:?}", p))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let release = otp_release()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<CookieEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| {
            let (outcome, body_hex, detail) = parse_cookie_outcome(line)?;
            Ok(CookieEntry {
                description: input.description.clone(),
                content_hex: input.content_hex.clone(),
                mode: input.mode,
                outcome,
                body_hex,
                detail,
            })
        })
        .collect::<Result<_, String>>()?;

    let header = format!(
        "# cookie_oracle.toml -- committed differential oracle for rizer-cookie\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-cookie-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/cookie/probe.erl (verbatim copy of\n\
         #              auth.erl's check_attributes + check_cookie + check_cookie1)\n\
         # Inputs:      crates/xtask/oracles/cookie/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description -- human-readable label for the cookie scenario\n\
         #   content_hex -- hex bytes written to the probe's temp cookie file\n\
         #   mode        -- Unix permission triple (octal-as-decimal)\n\
         #   outcome     -- one of: ok | not_regular_file | bad_perms | empty | bad_chars | io\n\
         #   body_hex    -- present on `ok`: validated body bytes (hex)\n\
         #   detail      -- present on `not_regular_file` / `io`: parameter atom\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {} cookie oracle entries to {} (OTP {release})",
        count,
        output.display()
    );
    Ok(())
}

// ===========================================================================
// EPMD oracle (rizer-epmd encoders/decoders vs real OTP epmd daemon)
// ===========================================================================
//
// The probe starts a real epmd on a non-default port (14369) per scenario,
// executes the operation, captures the exact bytes exchanged, then kills the
// daemon. The xtask serialises the curated inputs to TSV and passes them to
// the probe; each output line is <description>\t<req_hex>\t<resp_hex>.
//
// TSV format consumed by probe.erl:
//   <desc>\top=<op>\t<key=value>...\tpreregister:<name>:<port>,...
// where the preregister token is always the last token and "preregister:"
// (no nodes) encodes an empty preregister list.

const EPMD_PROBE_REL: &str = "oracles/epmd/probe.erl";
const EPMD_INPUTS_REL: &str = "oracles/epmd/inputs.toml";
const EPMD_ORACLE_REL: &str = "../rizer-epmd/tests/fixtures/epmd_oracle.toml";

/// One pre-registration entry: a node to register before the main operation.
#[derive(Debug, Deserialize, Clone)]
struct EpmdPreregEntry {
    name: String,
    port: u16,
}

/// One curated EPMD scenario from inputs.toml.
#[derive(Debug, Deserialize)]
struct EpmdInput {
    description: String,
    op: String,
    // register fields
    name: Option<String>,
    port: Option<u16>,
    node_type: Option<String>,
    highest_version: Option<u16>,
    lowest_version: Option<u16>,
    extra_hex: Option<String>,
    // port_please field
    target: Option<String>,
    // shared
    #[serde(default)]
    preregister: Vec<EpmdPreregEntry>,
}

/// One entry in the committed oracle file.
#[derive(Serialize, Deserialize)]
struct EpmdEntry {
    description: String,
    req_hex: String,
    resp_hex: String,
}

/// Serialise an `EpmdInput` to the TSV line format consumed by probe.erl.
///
/// Format: `<desc>\top=<op>\t<key=val>...\tpreregister:<name>:<port>,...`
fn epmd_input_to_tsv(input: &EpmdInput) -> String {
    let mut tokens: Vec<String> = Vec::new();
    tokens.push(input.description.clone());
    tokens.push(format!("op={}", input.op));

    match input.op.as_str() {
        "register" => {
            let name = input.name.as_deref().unwrap_or("");
            let port = input.port.unwrap_or(0);
            let node_type = input.node_type.as_deref().unwrap_or("Normal");
            let hi = input.highest_version.unwrap_or(6);
            let lo = input.lowest_version.unwrap_or(6);
            let extra = input.extra_hex.as_deref().unwrap_or("");
            tokens.push(format!("name={name}"));
            tokens.push(format!("port={port}"));
            tokens.push(format!("node_type={node_type}"));
            tokens.push(format!("highest_version={hi}"));
            tokens.push(format!("lowest_version={lo}"));
            tokens.push(format!("extra_hex={extra}"));
        }
        "port_please" => {
            let target = input.target.as_deref().unwrap_or("");
            tokens.push(format!("target={target}"));
        }
        "names" | "kill" => {
            // No additional params.
        }
        other => {
            // Should not happen with a valid inputs.toml, but surface it.
            tokens.push(format!("unknown_op={other}"));
        }
    }

    // Preregister token: always present as the last token.
    let prereg: String = input
        .preregister
        .iter()
        .map(|e| format!("{}:{}", e.name, e.port))
        .collect::<Vec<_>>()
        .join(",");
    tokens.push(format!("preregister:{prereg}"));

    tokens.join("\t")
}

/// Parse one probe output line into an `EpmdEntry`.
///
/// Expected format: `<description>\t<req_hex>\t<resp_hex>`
fn parse_epmd_line(input: &EpmdInput, line: &str) -> Result<EpmdEntry, String> {
    let parts: Vec<&str> = line.splitn(3, '\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "malformed probe output line for {:?}: {line:?}",
            input.description
        ));
    }
    if parts[0] != input.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            input.description, parts[0]
        ));
    }
    let req_hex = parts[1].to_string();
    let resp_hex = parts.get(2).map(|s| s.to_string()).unwrap_or_default();

    Ok(EpmdEntry {
        description: input.description.clone(),
        req_hex,
        resp_hex,
    })
}

/// Regenerate the rizer-epmd differential oracle by driving
/// `oracles/epmd/probe.erl` against a real EPMD daemon on a non-default
/// port. Requires OTP (`escript`, `epmd`) on `PATH` (pinned via
/// `mise.toml`). See ADR 0008.
pub fn gen_epmd_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(EPMD_PROBE_REL);
    let output = dir.join(EPMD_ORACLE_REL);

    let inputs: Vec<EpmdInput> = load_inputs(&dir.join(EPMD_INPUTS_REL))?;

    let stdin_lines: Vec<String> = inputs.iter().map(epmd_input_to_tsv).collect();

    let release = otp_release()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<EpmdEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_epmd_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# epmd_oracle.toml -- committed differential oracle for rizer-epmd\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-epmd-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/epmd/probe.erl\n\
         # Inputs:      crates/xtask/oracles/epmd/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description -- human-readable scenario label\n\
         #   req_hex     -- hex-encoded bytes of the complete request frame\n\
         #                  (2-byte length prefix + tag + body, as written to wire)\n\
         #   resp_hex    -- hex-encoded bytes of the daemon's response\n\
         #\n\
         # Reproducibility caveat: the `creation` field in ALIVE2_X_RESP\n\
         # responses (register_*) is nondeterministic per fresh daemon, so\n\
         # the trailing 4 bytes of those resp_hex values drift across regens.\n\
         # The Rust oracle test asserts structural fields (accepted, raw_result)\n\
         # rather than byte-equality on resp_hex for register entries; all\n\
         # other entries are byte-stable.\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} epmd oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

// ===========================================================================
// Erl-AST oracle (rizer-erl-ast::parse_forms vs OTP compile + beam_lib)
// ===========================================================================
//
// The probe compiles each curated Erlang source module via compile:file/2
// with debug_info, extracts the absform list from the Dbgi chunk, and emits:
//   description\tabsform_etf_hex\tfingerprint
//
// The Rust oracle test decodes absform_etf_hex, runs parse_forms, computes
// a matching fingerprint, and asserts equality per entry.

const ERL_AST_PROBE_REL: &str = "oracles/erl-ast/probe.erl";
const ERL_AST_INPUTS_REL: &str = "oracles/erl-ast/inputs.toml";
const ERL_AST_ORACLE_REL: &str = "../rizer-erl-ast/tests/fixtures/erl_ast_oracle.toml";

#[derive(Debug, Deserialize)]
struct ErlAstInput {
    description: String,
    source: String,
}

#[derive(Serialize)]
struct ErlAstEntry {
    description: String,
    absform_etf_hex: String,
    fingerprint: String,
}

fn parse_erl_ast_line(input: &ErlAstInput, line: &str) -> Result<ErlAstEntry, String> {
    let parts: Vec<&str> = line.splitn(3, '\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "malformed probe line for {:?}: {line:?}",
            input.description
        ));
    }
    if parts[0] != input.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            input.description, parts[0]
        ));
    }
    if parts[1].starts_with("error:") {
        return Err(format!(
            "probe returned error for {:?}: {}",
            input.description, parts[1]
        ));
    }
    let absform_etf_hex = parts[1].to_string();
    let fingerprint = parts.get(2).unwrap_or(&"").to_string();
    Ok(ErlAstEntry {
        description: input.description.clone(),
        absform_etf_hex,
        fingerprint,
    })
}

// ===========================================================================
// Erldist oracle (rizer-erldist handshake + dist-message state machine
//                 vs real OTP distribution wire bytes)
// ===========================================================================
//
// The probe acts as a TCP acceptor, runs the OTP distribution handshake
// against real OTP `erl` subprocesses, and captures the raw byte streams
// in both directions. Each oracle entry carries the full byte exchange for
// one curated scenario (handshake completion, bad-cookie rejection, and
// several post-handshake control messages).
//
// The Rust oracle test drives our Handshake::accept state machine over the
// wire_from_peer_hex bytes and asserts the emitted HandshakeEvents match the
// expected structural shape per scenario. Because handshake bytes carry
// non-deterministic random challenges, the test asserts structural decoding
// rather than byte equality on handshake-carrying entries.

const ERLDIST_PROBE_REL: &str = "oracles/erldist/probe.erl";
const ERLDIST_INPUTS_REL: &str = "oracles/erldist/inputs.toml";
const ERLDIST_ORACLE_REL: &str = "../rizer-erldist/tests/fixtures/erldist_oracle.toml";

/// One curated erldist input scenario.
#[derive(Debug, Deserialize)]
struct ErldistInput {
    description: String,
    scenario_op: String,
    cookie: String,
    #[serde(default)]
    acceptor_cookie: Option<String>,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// One committed oracle entry.
#[derive(Serialize, Deserialize)]
struct ErldistEntry {
    /// Human-readable scenario label.
    description: String,
    /// Hex-encoded bytes the probe (acceptor) sent to OTP.
    wire_to_peer_hex: String,
    /// Hex-encoded bytes the OTP node (initiator) sent to the probe.
    wire_from_peer_hex: String,
}

/// Convert an `ErldistInput` to the TSV line sent to the probe on stdin.
///
/// Format: `<description>\t<scenario_op>=<op>\t<cookie>=<c>[\t<key>=<val>...]`
fn erldist_input_to_tsv(input: &ErldistInput) -> String {
    let mut parts = vec![
        input.description.clone(),
        format!("scenario_op={}", input.scenario_op),
        format!("cookie={}", input.cookie),
    ];
    if let Some(ref ac) = input.acceptor_cookie {
        parts.push(format!("acceptor_cookie={ac}"));
    }
    if let Some(ref t) = input.target {
        parts.push(format!("target={t}"));
    }
    if let Some(ref m) = input.message {
        parts.push(format!("message={m}"));
    }
    parts.join("\t")
}

/// Parse one probe output line into an `ErldistEntry`.
///
/// Expected format: `<description>\t<to_peer_hex>\t<from_peer_hex>`
fn parse_erldist_line(input: &ErldistInput, line: &str) -> Result<ErldistEntry, String> {
    let parts: Vec<&str> = line.splitn(3, '\t').collect();
    if parts.len() < 3 {
        return Err(format!(
            "malformed probe output for {:?}: {line:?}",
            input.description
        ));
    }
    if parts[0] != input.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            input.description, parts[0]
        ));
    }
    Ok(ErldistEntry {
        description: input.description.clone(),
        wire_to_peer_hex: parts[1].to_string(),
        wire_from_peer_hex: parts[2].to_string(),
    })
}

/// Regenerate the rizer-erldist differential oracle by driving
/// `oracles/erldist/probe.erl` against real OTP `erl` subprocesses.
///
/// Requires OTP (`escript`, `erl`, `epmd`) on `PATH` (pinned via
/// `mise.toml`). See ADR 0008.
pub fn gen_erldist_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(ERLDIST_PROBE_REL);
    let output = dir.join(ERLDIST_ORACLE_REL);

    let inputs: Vec<ErldistInput> = load_inputs(&dir.join(ERLDIST_INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(erldist_input_to_tsv).collect();

    let release = otp_release()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<ErldistEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_erldist_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# erldist_oracle.toml -- committed differential oracle for rizer-erldist\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-erldist-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/erldist/probe.erl\n\
         # Inputs:      crates/xtask/oracles/erldist/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description        -- human-readable scenario label\n\
         #   wire_to_peer_hex   -- hex-encoded bytes the probe (acceptor) sent\n\
         #   wire_from_peer_hex -- hex-encoded bytes the OTP node (initiator) sent\n\
         #\n\
         # Reproducibility caveat: handshake bytes carry a non-deterministic\n\
         # random challenge, so byte-equality holds only for tick frames and\n\
         # fully-deterministic post-handshake messages. The Rust oracle test\n\
         # asserts structural decoding rather than byte-equality on\n\
         # wire_*_hex for handshake-carrying entries.\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} erldist oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

// ===========================================================================
// RPC oracle (rizer-rpc gen_call / gen_cast wire shapes vs real OTP
//             rpc:call / rpc:cast byte streams captured from the wire)
// ===========================================================================
//
// The probe acts as a TCP acceptor, runs the OTP distribution handshake
// against real OTP `erl` subprocesses (reusing the erldist probe's
// machinery), and after the handshake captures the single post-handshake
// dist frame (the REG_SEND carrying the gen_call or gen_cast envelope
// directed at the rex registered name).
//
// The Rust oracle test drives our Handshake::accept state machine over the
// wire_from_peer_hex bytes, converts into a Connection, and feeds the
// residual post-handshake bytes through it, asserting that the decoded
// DistMessage::RegSend has to_name == "rex" and the expected envelope shape.

const RPC_PROBE_REL: &str = "oracles/rpc/probe.erl";
const RPC_INPUTS_REL: &str = "oracles/rpc/inputs.toml";
const RPC_ORACLE_REL: &str = "../rizer-rpc/tests/fixtures/rpc_oracle.toml";

/// One curated RPC input scenario.
#[derive(Debug, Deserialize)]
struct RpcInput {
    description: String,
    scenario_op: String,
    module: String,
    function: String,
    args: String,
    cookie: String,
}

/// One committed oracle entry.
#[derive(Serialize, Deserialize)]
struct RpcEntry {
    /// Human-readable scenario label.
    description: String,
    /// Hex-encoded bytes the probe (acceptor) sent to OTP.
    wire_to_peer_hex: String,
    /// Hex-encoded bytes the OTP node (initiator) sent to the probe.
    wire_from_peer_hex: String,
}

/// Convert an `RpcInput` to the TSV line sent to the probe on stdin.
fn rpc_input_to_tsv(input: &RpcInput) -> String {
    [
        input.description.clone(),
        format!("scenario_op={}", input.scenario_op),
        format!("module={}", input.module),
        format!("function={}", input.function),
        format!("args={}", input.args),
        format!("cookie={}", input.cookie),
    ]
    .join("\t")
}

/// Parse one probe output line into an `RpcEntry`.
///
/// Expected format: `<description>\t<to_peer_hex>\t<from_peer_hex>`
fn parse_rpc_line(input: &RpcInput, line: &str) -> Result<RpcEntry, String> {
    let parts: Vec<&str> = line.splitn(3, '\t').collect();
    if parts.len() < 3 {
        return Err(format!(
            "malformed probe output for {:?}: {line:?}",
            input.description
        ));
    }
    if parts[0] != input.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            input.description, parts[0]
        ));
    }
    Ok(RpcEntry {
        description: input.description.clone(),
        wire_to_peer_hex: parts[1].to_string(),
        wire_from_peer_hex: parts[2].to_string(),
    })
}

/// Regenerate the rizer-rpc differential oracle by driving
/// `oracles/rpc/probe.erl` against real OTP `erl` subprocesses.
///
/// Requires OTP (`escript`, `erl`, `epmd`) on `PATH` (pinned via
/// `mise.toml`). See ADR 0008.
pub fn gen_rpc_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(RPC_PROBE_REL);
    let output = dir.join(RPC_ORACLE_REL);

    let inputs: Vec<RpcInput> = load_inputs(&dir.join(RPC_INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(rpc_input_to_tsv).collect();

    let release = otp_release()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<RpcEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_rpc_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# rpc_oracle.toml -- committed differential oracle for rizer-rpc\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-rpc-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/rpc/probe.erl\n\
         # Inputs:      crates/xtask/oracles/rpc/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description        -- human-readable scenario label\n\
         #   wire_to_peer_hex   -- hex-encoded bytes the probe (acceptor) sent\n\
         #   wire_from_peer_hex -- hex-encoded bytes the OTP node (initiator) sent\n\
         #\n\
         # Reproducibility caveat: handshake bytes carry a non-deterministic\n\
         # random challenge. The Rust oracle test asserts structural decoding\n\
         # (RegSend to rex, gen_call/gen_cast envelope shape) rather than\n\
         # byte-equality.\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} rpc oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

// ===========================================================================
// Spec oracle (rizer-spec structural view vs OTP compile + spec/type/callback
//              attribute extraction)
// ===========================================================================
//
// The probe compiles each curated Erlang source module via compile:file/2 with
// debug_info, extracts the absform list from the Dbgi chunk, and emits:
//   description\tabsform_etf_hex\tspec_fingerprint
//
// The spec_fingerprint is a deterministic structural summary of the
// spec/type/callback content of the form list, in the format:
//   "specs:[name/A,...]|types:[kind:name/A,...]|callbacks:[name/A,...]
//    |exported:[name/A,...]|optional:[name/A,...]"
//
// The Rust oracle test decodes absform_etf_hex, runs parse_forms, builds a
// SpecDb via rizer_spec::from_forms, computes the matching fingerprint,
// and asserts equality per entry.

const SPEC_PROBE_REL: &str = "oracles/spec/probe.erl";
const SPEC_INPUTS_REL: &str = "oracles/spec/inputs.toml";
const SPEC_ORACLE_REL: &str = "../rizer-spec/tests/fixtures/spec_oracle.toml";

#[derive(Debug, Deserialize)]
struct SpecInput {
    description: String,
    source: String,
}

#[derive(Serialize)]
struct SpecEntry {
    description: String,
    absform_etf_hex: String,
    fingerprint: String,
}

fn parse_spec_line(input: &SpecInput, line: &str) -> Result<SpecEntry, String> {
    let parts: Vec<&str> = line.splitn(3, '\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "malformed probe line for {:?}: {line:?}",
            input.description
        ));
    }
    if parts[0] != input.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            input.description, parts[0]
        ));
    }
    if parts[1].starts_with("error:") {
        return Err(format!(
            "probe returned error for {:?}: {}",
            input.description, parts[1]
        ));
    }
    let absform_etf_hex = parts[1].to_string();
    let fingerprint = parts.get(2).unwrap_or(&"").to_string();
    Ok(SpecEntry {
        description: input.description.clone(),
        absform_etf_hex,
        fingerprint,
    })
}

/// Regenerate the rizer-spec structural oracle by driving
/// `oracles/spec/probe.erl` over the curated Erlang source modules in
/// `oracles/spec/inputs.toml`. Requires OTP on `PATH` (pinned via
/// `mise.toml`). See ADR 0008.
pub fn gen_spec_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(SPEC_PROBE_REL);
    let output = dir.join(SPEC_ORACLE_REL);

    let inputs: Vec<SpecInput> = load_inputs(&dir.join(SPEC_INPUTS_REL))?;

    let mut blob = String::new();
    for input in &inputs {
        blob.push_str(&input.description);
        blob.push('\n');
        blob.push_str(input.source.trim());
        blob.push('\n');
        blob.push_str("===END===\n");
    }

    let release = otp_release()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe_blob(probe_cmd, &blob, inputs.len())?;

    let entries: Vec<SpecEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_spec_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# spec_oracle.toml -- committed differential oracle for rizer-spec\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-spec-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/spec/probe.erl\n\
         # Inputs:      crates/xtask/oracles/spec/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description     -- human-readable label for the curated source\n\
         #   absform_etf_hex -- hex of term_to_binary(Forms) for the bare form list\n\
         #   fingerprint     -- structural summary of the SpecDb the form list induces:\n\
         #                      \"specs:[name/A,...]|types:[kind:name/A,...]|\n\
         #                       callbacks:[name/A,...]|exported:[name/A,...]|\n\
         #                       optional:[name/A,...]\"\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} spec oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

pub fn gen_erl_ast_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(ERL_AST_PROBE_REL);
    let output = dir.join(ERL_AST_ORACLE_REL);

    let inputs: Vec<ErlAstInput> = load_inputs(&dir.join(ERL_AST_INPUTS_REL))?;

    // Build the multi-line stdin blob. Each block: description line, source
    // lines, sentinel ===END===. The probe emits one output line per block.
    let mut blob = String::new();
    for input in &inputs {
        blob.push_str(&input.description);
        blob.push('\n');
        blob.push_str(input.source.trim());
        blob.push('\n');
        blob.push_str("===END===\n");
    }

    let release = otp_release()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe_blob(probe_cmd, &blob, inputs.len())?;

    let entries: Vec<ErlAstEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_erl_ast_line(input, line))
        .collect::<Result<_, _>>()?;
    // Preserve input order so entries match the curated progression.

    let header = format!(
        "# erl_ast_oracle.toml -- committed differential oracle for rizer-erl-ast\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-erl-ast-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/erl-ast/probe.erl\n\
         # Inputs:      crates/xtask/oracles/erl-ast/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description     -- human-readable label for the curated source\n\
         #   absform_etf_hex -- hex of term_to_binary(Forms) for the bare form list\n\
         #                      (without the raw_abstract_v1 wrapper beam_lib adds)\n\
         #   fingerprint     -- structural summary: module:M|exports:N|functions:[f/A,...]|forms:[tag,...]\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} erl-ast oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

// ===========================================================================
// Appup fixtures (rizer-appup ETF fixture corpus)
// ===========================================================================
//
// The probe calls file:consult/1 on each .appup source file and emits the
// resulting term as ETF hex. The Rust realfixture test decodes each ETF
// blob, runs from_term, pretty-prints, and re-parses, asserting structural
// equality on both round-trip legs.
//
// Inputs index a workspace-relative path to each .appup source file.
// Output goes to crates/rizer-appup/tests/fixtures/ as a TOML oracle file.

const APPUP_PROBE_REL: &str = "oracles/appup/probe.erl";
const APPUP_INPUTS_REL: &str = "oracles/appup/inputs.toml";
const APPUP_ORACLE_REL: &str = "../rizer-appup/tests/fixtures/appup_fixtures.toml";

#[derive(Debug, Deserialize)]
struct AppupInput {
    description: String,
    path: String,
}

#[derive(Serialize, Deserialize)]
struct AppupEntry {
    description: String,
    /// Hex-encoded ETF bytes of the appup term from `file:consult/1`.
    etf_hex: String,
}

fn parse_appup_line(input: &AppupInput, line: &str) -> Result<AppupEntry, String> {
    let (echo, rest) = line
        .split_once('\t')
        .ok_or_else(|| format!("probe output line missing tab: {line:?}"))?;
    if echo != input.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            input.description, echo
        ));
    }
    if let Some(err) = rest.strip_prefix("error:") {
        return Err(format!(
            "probe returned error for {:?}: {err}",
            input.description
        ));
    }
    Ok(AppupEntry {
        description: input.description.clone(),
        etf_hex: rest.to_string(),
    })
}

/// Regenerate the rizer-appup fixture ETF corpus by driving
/// `oracles/appup/probe.erl` over the curated `.appup` source files in
/// `oracles/appup/inputs.toml`.
///
/// Requires OTP (`escript`) on `PATH` (pinned via `mise.toml`).
/// See ADR 0008.
pub fn gen_appup_fixtures() -> Result<(), String> {
    let dir = xtask_dir();
    let workspace_root = dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let probe = dir.join(APPUP_PROBE_REL);
    let output = dir.join(APPUP_ORACLE_REL);

    let inputs: Vec<AppupInput> = load_inputs(&dir.join(APPUP_INPUTS_REL))?;

    // The probe expects `<description>\t<absolute-path>` per line.
    let stdin_lines: Vec<String> = inputs
        .iter()
        .map(|i| {
            let abs = workspace_root.join(&i.path);
            let abs_str = abs
                .to_str()
                .ok_or_else(|| format!("non-UTF-8 path for {:?}", i.description))?;
            Ok(format!("{}\t{abs_str}", i.description))
        })
        .collect::<Result<_, String>>()?;

    let release = otp_release()?;

    let mut probe_cmd = std::process::Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<AppupEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_appup_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# appup_fixtures.toml -- ETF fixture corpus for rizer-appup\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-appup-fixtures\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/appup/probe.erl\n\
         # Inputs:      crates/xtask/oracles/appup/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description -- human-readable label for the appup file\n\
         #   etf_hex     -- hex of term_to_binary(Term) for the single top-level term\n\
         #                  from file:consult/1. The term is the 3-tuple\n\
         #                  {{Vsn, Upgrades, Downgrades}} per the appup grammar.\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} appup fixture entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

// ===========================================================================
// Relup fixtures (rizer-relup ETF fixture corpus)
// ===========================================================================
//
// The probe calls file:consult/1 on each .relup source file and emits the
// resulting term as ETF hex. The Rust realfixture test decodes each ETF
// blob and calls from_term, asserting success and ASCII print output.
//
// Inputs index a workspace-relative path to each .relup source file.
// Output goes to crates/rizer-relup/tests/fixtures/ as a TOML oracle file.

const RELUP_PROBE_REL: &str = "oracles/relup/probe.erl";
const RELUP_INPUTS_REL: &str = "oracles/relup/inputs.toml";
const RELUP_ORACLE_REL: &str = "../rizer-relup/tests/fixtures/relup_fixtures.toml";

#[derive(Debug, Deserialize)]
struct RelupInput {
    description: String,
    path: String,
}

#[derive(Serialize, Deserialize)]
struct RelupEntry {
    description: String,
    /// Hex-encoded ETF bytes of the relup term from `file:consult/1`.
    etf_hex: String,
}

fn parse_relup_line(input: &RelupInput, line: &str) -> Result<RelupEntry, String> {
    let (echo, rest) = line
        .split_once('\t')
        .ok_or_else(|| format!("probe output line missing tab: {line:?}"))?;
    if echo != input.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            input.description, echo
        ));
    }
    if let Some(err) = rest.strip_prefix("error:") {
        return Err(format!(
            "probe returned error for {:?}: {err}",
            input.description
        ));
    }
    Ok(RelupEntry {
        description: input.description.clone(),
        etf_hex: rest.to_string(),
    })
}

/// Regenerate the rizer-relup fixture ETF corpus by driving
/// `oracles/relup/probe.erl` over the curated `.relup` source files in
/// `oracles/relup/inputs.toml`.
///
/// Requires OTP (`escript`) on `PATH` (pinned via `mise.toml`).
/// See ADR 0008.
pub fn gen_relup_fixtures() -> Result<(), String> {
    let dir = xtask_dir();
    let workspace_root = dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let probe = dir.join(RELUP_PROBE_REL);
    let output = dir.join(RELUP_ORACLE_REL);

    let inputs: Vec<RelupInput> = load_inputs(&dir.join(RELUP_INPUTS_REL))?;

    // The probe expects `<description>\t<absolute-path>` per line.
    let stdin_lines: Vec<String> = inputs
        .iter()
        .map(|i| {
            let abs = workspace_root.join(&i.path);
            let abs_str = abs
                .to_str()
                .ok_or_else(|| format!("non-UTF-8 path for {:?}", i.description))?;
            Ok(format!("{}\t{abs_str}", i.description))
        })
        .collect::<Result<_, String>>()?;

    let release = otp_release()?;

    let mut probe_cmd = std::process::Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<RelupEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_relup_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# relup_fixtures.toml -- ETF fixture corpus for rizer-relup\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-relup-fixtures\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/relup/probe.erl\n\
         # Inputs:      crates/xtask/oracles/relup/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description -- human-readable label for the relup file\n\
         #   etf_hex     -- hex of term_to_binary(Term) for the single top-level term\n\
         #                  from file:consult/1. The term is the 3-tuple\n\
         #                  {{Vsn, [{{UpFromVsn, Descr, Instructions}}],\n\
         #                         [{{DownToVsn, Descr, Instructions}}]}}\n\
         #                  per the relup grammar.\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} relup fixture entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

// ===========================================================================
// Release fixtures (rizer-release tarball corpus)
// ===========================================================================
//
// At v0.1 the fixtures are hand-built in Rust via `build.rs` in
// `crates/rizer-release`. There is no escript-based systools probe yet.
// This command re-triggers the build.rs logic by deleting the committed
// fixture files and running `cargo build -p rizer-release`, which causes
// `build.rs` to regenerate them.
//
// A future revision will replace this with an escript probe that calls
// `systools:make_tar/2` against a real OTP installation.

// ===========================================================================
// Erl-term oracle (rizer-erl-term vs OTP erl_parse:parse_term/1)
// ===========================================================================
//
// The probe calls erl_parse:parse_term/1 on each curated Erlang source snippet
// and emits the resulting term as ETF hex. The Rust oracle test parses the
// snippet with our parser, encodes the result via rizer_etf::encode_with_prefix,
// and compares byte-for-byte.
//
// Map entries get a structural-equality variant since ETF map encoding key
// order is non-deterministic (OTP may reorder keys).

const ERL_TERM_PROBE_REL: &str = "oracles/erl-term/probe.erl";
const ERL_TERM_INPUTS_REL: &str = "oracles/erl-term/inputs.toml";
const ERL_TERM_ORACLE_REL: &str = "../rizer-erl-term/tests/fixtures/erl_term_oracle.toml";

#[derive(Debug, Deserialize)]
struct ErlTermInput {
    description: String,
    source: String,
}

#[derive(Serialize)]
struct ErlTermEntry {
    description: String,
    source: String,
    encoded_hex: String,
}

fn parse_erl_term_line(input: &ErlTermInput, line: &str) -> Result<ErlTermEntry, String> {
    let (echo, rest) = line
        .split_once('\t')
        .ok_or_else(|| format!("probe output line missing tab: {line:?}"))?;
    if echo != input.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            input.description, echo
        ));
    }
    if rest.starts_with("error:") {
        return Err(format!(
            "probe returned error for {:?} (source={:?}): {rest}",
            input.description, input.source
        ));
    }
    Ok(ErlTermEntry {
        description: input.description.clone(),
        source: input.source.clone(),
        encoded_hex: rest.to_string(),
    })
}

/// Regenerate the rizer-erl-term differential oracle by driving
/// `oracles/erl-term/probe.erl` over the curated Erlang source snippets in
/// `oracles/erl-term/inputs.toml`.
///
/// Requires OTP (`escript`) on `PATH` (pinned via `mise.toml`).
/// See ADR 0008.
pub fn gen_erl_term_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(ERL_TERM_PROBE_REL);
    let output = dir.join(ERL_TERM_ORACLE_REL);

    let inputs: Vec<ErlTermInput> = load_inputs(&dir.join(ERL_TERM_INPUTS_REL))?;

    // The probe expects `<description>\t<source>` per line.
    let stdin_lines: Vec<String> = inputs
        .iter()
        .map(|i| format!("{}\t{}", i.description, i.source))
        .collect();

    let release = otp_release()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<ErlTermEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_erl_term_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# erl_term_oracle.toml -- committed differential oracle for rizer-erl-term\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-erl-term-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/erl-term/probe.erl\n\
         # Inputs:      crates/xtask/oracles/erl-term/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- human-readable label for the input case\n\
         #   source       -- Erlang source text fed to erl_parse:parse_term/1\n\
         #   encoded_hex  -- hex of term_to_binary(Term) (includes 131 prefix)\n\
         #\n\
         # Note: entries whose source contains a map literal are asserted\n\
         # structurally (decode both sides, compare Term values) rather than\n\
         # byte-for-byte, since OTP may emit map keys in a different order than\n\
         # our encoder.\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} erl-term oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

/// Regenerate the rizer-release test fixture tarballs.
///
/// At v0.1 this invokes `cargo build -p rizer-release` after deleting the
/// existing fixture files so that `build.rs` regenerates them. No OTP
/// required. See `crates/rizer-release/tests/fixtures/README.md`.
pub fn gen_release_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dir = workspace_root.join("crates/rizer-release/tests/fixtures");

    // Delete existing fixture tarballs so build.rs regenerates them.
    for name in &["minimal_release.tar", "comprehensive_release.tar.gz"] {
        let path = fixtures_dir.join(name);
        if path.exists() {
            std::fs::remove_file(&path).map_err(|e| format!("removing {}: {e}", path.display()))?;
            eprintln!("removed {}", path.display());
        }
    }

    // Trigger a build of rizer-release; build.rs will regenerate the fixtures.
    let status = std::process::Command::new("cargo")
        .args(["build", "-p", "rizer-release"])
        .current_dir(&workspace_root)
        .status()
        .map_err(|e| format!("spawning cargo build: {e}"))?;

    if !status.success() {
        return Err(format!(
            "cargo build -p rizer-release failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }

    eprintln!("release fixtures regenerated in {}", fixtures_dir.display());
    Ok(())
}

// ===========================================================================
// HCR-safety fixtures (rizer-hcr-safety BEAM-pair corpus)
// ===========================================================================
//
// Each fixture pair consists of two .beam files compiled from source files
// under `oracles/hcr-safety/`. The v1 and v2 sources define the same
// module name; `erlc +debug_info` is invoked for each. v2 sources are
// copied to a temp directory under the module name before compilation so
// that erlc does not complain about filename/module mismatches.
//
// Output .beam files land in
// `crates/rizer-hcr-safety/tests/fixtures/<pair-name>/`.
// A manifest TOML (`manifest.toml`) alongside records provenance.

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

    let status = Command::new("erlc")
        .args(["+debug_info", module_erl.to_str().expect("valid UTF-8")])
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

// ===========================================================================
// App-resource fixtures (rizer-app-resource source corpus)
// ===========================================================================
//
// Copies OTP-shipped `.app.src` files from `~/github/erlang/otp/lib/` into
// `crates/rizer-app-resource/tests/fixtures/`. No OTP toolchain invocation
// required -- the command copies text files directly.
//
// The hand-crafted `minimal_invalid.app.src` fixture is NOT overwritten by
// this command; it lives only in the repo and must be maintained manually.

struct AppResourceFixture {
    /// Name written to the destination filename.
    dest_name: &'static str,
    /// Path relative to `~/github/erlang/otp/`.
    otp_rel_path: &'static str,
}

const APP_RESOURCE_FIXTURES: &[AppResourceFixture] = &[
    AppResourceFixture {
        dest_name: "kernel.app.src",
        otp_rel_path: "lib/kernel/src/kernel.app.src",
    },
    AppResourceFixture {
        dest_name: "stdlib.app.src",
        otp_rel_path: "lib/stdlib/src/stdlib.app.src",
    },
    AppResourceFixture {
        dest_name: "sasl.app.src",
        otp_rel_path: "lib/sasl/src/sasl.app.src",
    },
    AppResourceFixture {
        dest_name: "runtime_tools.app.src",
        otp_rel_path: "lib/runtime_tools/src/runtime_tools.app.src",
    },
];

/// Copy OTP-shipped `.app.src` fixtures into the rizer-app-resource test
/// fixtures directory.
///
/// The hand-crafted `minimal_invalid.app.src` fixture is not touched.
pub fn gen_app_resource_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join("crates/rizer-app-resource/tests/fixtures");

    let home =
        std::env::var("HOME").map_err(|_| "HOME environment variable not set".to_string())?;
    let otp_root = std::path::PathBuf::from(home).join("github/erlang/otp");

    if !otp_root.exists() {
        return Err(format!(
            "OTP source tree not found at {}; clone it first",
            otp_root.display()
        ));
    }

    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let mut count = 0usize;
    for fixture in APP_RESOURCE_FIXTURES {
        let src = otp_root.join(fixture.otp_rel_path);
        let dest = fixtures_dest.join(fixture.dest_name);

        let content =
            fs::read_to_string(&src).map_err(|e| format!("reading {}: {e}", src.display()))?;

        fs::write(&dest, &content).map_err(|e| format!("writing {}: {e}", dest.display()))?;

        eprintln!("copied {} -> {}", src.display(), dest.display());
        count += 1;
    }

    let release = otp_release()?;

    eprintln!(
        "wrote {count} app-resource fixtures to {} (OTP {release})",
        fixtures_dest.display()
    );
    eprintln!("note: minimal_invalid.app.src is hand-crafted and not regenerated here");
    Ok(())
}

// ===========================================================================
// Crashdump fixtures (rizer-crashdump real-fixture corpus)
// ===========================================================================
//
// Spins up ephemeral OTP nodes, triggers erlang:halt/1 with a known reason,
// and copies the resulting erl_crash.dump to the fixtures directory.
//
// The `with-distribution` fixture is hand-crafted because connecting two
// nodes reliably in a synchronous xtask is brittle (EPMD port conflicts,
// race conditions at connect). We note the hand-crafted deviation in
// `tests/fixtures/README.md`.
//
// Fixture names and their generation strategies:
//   minimal.dump            -- erlang:halt("test crash") on a fresh node.
//   with-many-processes.dump -- spawns 1500 waiting processes then halts.
//   with-distribution.dump  -- hand-crafted (see README.md in fixtures dir).

/// Generate the rizer-crashdump real-fixture crash dumps.
pub fn gen_crashdump_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join("crates/rizer-crashdump/tests/fixtures");
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;

    // Generate minimal.dump.
    eprintln!("gen-crashdump-fixtures: generating minimal.dump ...");
    gen_dump_with_eval(
        &fixtures_dest.join("minimal.dump"),
        "erlang:halt(\"test crash\").",
    )?;

    // Generate with-many-processes.dump.
    eprintln!("gen-crashdump-fixtures: generating with-many-processes.dump ...");
    gen_dump_with_eval(
        &fixtures_dest.join("with-many-processes.dump"),
        "[spawn(fun() -> receive after infinity -> ok end end) || _ <- lists:seq(1, 1500)], \
         erlang:halt(\"many processes\").",
    )?;

    eprintln!(
        "gen-crashdump-fixtures: wrote 2 fixtures to {} (OTP {release})",
        fixtures_dest.display()
    );
    eprintln!(
        "gen-crashdump-fixtures: with-distribution.dump is hand-crafted; \
         see tests/fixtures/README.md"
    );
    Ok(())
}

/// Spawn an OTP node with `-noshell`, run `eval_expr`, and copy the resulting
/// `erl_crash.dump` to `dest_path`.
fn gen_dump_with_eval(dest_path: &Path, eval_expr: &str) -> Result<(), String> {
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let dump_path = tmpdir.path().join("erl_crash.dump");

    let mut cmd = Command::new("erl");
    cmd.args(["-noshell", "-eval", eval_expr])
        .current_dir(tmpdir.path())
        .env(
            "ERL_CRASH_DUMP",
            dump_path.to_str().unwrap_or("erl_crash.dump"),
        );

    let out = cmd.output().map_err(|e| format!("spawning erl: {e}"))?;
    // erlang:halt exits non-zero; that's expected. Check that the dump was written.
    if !dump_path.exists() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "erl did not produce erl_crash.dump at {}; stderr: {}",
            dump_path.display(),
            stderr.trim()
        ));
    }

    fs::copy(&dump_path, dest_path)
        .map_err(|e| format!("copying dump to {}: {e}", dest_path.display()))?;
    eprintln!("  wrote {}", dest_path.display());
    Ok(())
}

// ===========================================================================
// Crashdump oracle (rizer-crashdump differential oracle)
// ===========================================================================
//
// Drives `oracles/crashdump/probe.erl` (an escript that reads each fixture
// and emits a TOML digest using crashdump_viewer's underlying parser) against
// every fixture and writes the oracle file.
//
// NOTE: `crashdump_viewer:start_link/1` requires a wx GUI backend which is
// not available in a headless CI environment. We use the lower-level
// `crashdump_viewer` parse functions directly in the probe by including only
// the observer application modules without starting the GUI. The probe is
// structured as an escript that loads the observer application modules in
// code-loading mode and calls the parse functions directly.

const CRASHDUMP_PROBE_REL: &str = "oracles/crashdump/probe.erl";
const CRASHDUMP_ORACLE_REL: &str = "../rizer-crashdump/tests/fixtures/crashdump_oracle.toml";
const CRASHDUMP_FIXTURE_NAMES: &[&str] = &[
    "minimal.dump",
    "with-many-processes.dump",
    "with-distribution.dump",
];

#[derive(Serialize)]
struct CrashdumpOracleEntry {
    fixture: String,
    slogan: String,
    system_version: String,
    // i64 throughout: -1 is the "unavailable" sentinel emitted by the probe
    // when a field cannot be extracted (matches the Deserialize side in
    // tests/oracle.rs which also uses i64).
    atom_count: i64,
    process_count: i64,
    port_count: i64,
    ets_table_count: i64,
    no_distribution: bool,
    visible_node_count: i64,
    hidden_node_count: i64,
    not_connected_count: i64,
    total_memory: Option<i64>,
    processes_memory: Option<i64>,
    system_memory: Option<i64>,
    atom_memory: Option<i64>,
    binary_memory: Option<i64>,
    code_memory: Option<i64>,
    ets_memory: Option<i64>,
    loaded_module_count: i64,
    truncated: bool,
    /// Verbatim contents of the `Taints:` line (NIFs / drivers with
    /// loaded native code). Empty string when absent. Kept as a String
    /// so `serde` writes an empty string in the TOML rather than
    /// omitting the field entirely.
    taints: String,
    /// Number of `=scheduler:N` sections in the dump.
    scheduler_count: i64,
    /// Number of `=dirty_cpu_scheduler:N` sections.
    dirty_cpu_scheduler_count: i64,
    /// Number of `=dirty_io_scheduler:N` sections.
    dirty_io_scheduler_count: i64,
    /// Whether the dump has a `=dirty_cpu_run_queue` section.
    dirty_cpu_run_queue: bool,
    /// Whether the dump has a `=dirty_io_run_queue` section.
    dirty_io_run_queue: bool,
    /// Number of `=allocator:Name` sections.
    allocator_count: i64,
    /// Number of `=timer:Pid` sections.
    timer_count: i64,
    /// Number of `=proc_stack:Pid` sections.
    proc_stack_count: i64,
    /// Number of `=fun` sections.
    fun_count: i64,
    /// Number of `=proc_heap:Pid` sections.
    proc_heap_count: i64,
    /// Number of `=proc_messages:Pid` sections.
    proc_messages_count: i64,
    /// Number of `=proc_dictionary:Pid` sections.
    proc_dictionary_count: i64,
    /// Whether the dump has a `=persistent_terms` section.
    persistent_terms_present: bool,
    /// Whether the dump has a `=literals` section.
    literals_present: bool,
    /// Number of `=binary:HexAddr` sections.
    binary_count: i64,
}

/// Regenerate the crashdump differential oracle.
pub fn gen_crashdump_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dir = workspace_root.join("crates/rizer-crashdump/tests/fixtures");
    let probe = xtask_dir.join(CRASHDUMP_PROBE_REL);
    let output = xtask_dir.join(CRASHDUMP_ORACLE_REL);

    if !probe.exists() {
        return Err(format!(
            "probe not found at {}; create it first",
            probe.display()
        ));
    }

    let release = otp_release()?;

    let fixture_paths: Vec<PathBuf> = CRASHDUMP_FIXTURE_NAMES
        .iter()
        .filter_map(|name| {
            let p = fixtures_dir.join(name);
            if p.exists() {
                Some(p)
            } else {
                eprintln!("gen-crashdump-oracle: skipping missing fixture {name}");
                None
            }
        })
        .collect();

    if fixture_paths.is_empty() {
        return Err("no crashdump fixtures found; run gen-crashdump-fixtures first".to_string());
    }

    let stdin_lines: Vec<String> = fixture_paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {:?}", p))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<CrashdumpOracleEntry> = fixture_paths
        .iter()
        .zip(&lines)
        .map(|(fixture_path, line)| parse_crashdump_oracle_line(fixture_path, line))
        .collect::<Result<_, String>>()?;

    let header = format!(
        "# crashdump_oracle.toml -- committed differential oracle for rizer-crashdump\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-crashdump-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/crashdump/probe.erl\n\
         # Fixtures:    crates/rizer-crashdump/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   fixture              -- fixture filename\n\
         #   slogan               -- crash reason\n\
         #   system_version       -- OTP system version string\n\
         #   atom_count           -- number of atoms at crash time\n\
         #   process_count        -- number of processes\n\
         #   port_count           -- number of ports\n\
         #   ets_table_count      -- number of ETS tables\n\
         #   no_distribution      -- true if node was not in a cluster\n\
         #   visible_node_count   -- visible peer nodes\n\
         #   hidden_node_count    -- hidden peer nodes\n\
         #   not_connected_count  -- not-connected peer nodes\n\
         #   total_memory         -- total memory in bytes\n\
         #   processes_memory     -- process heap memory in bytes\n\
         #   system_memory        -- system memory in bytes\n\
         #   atom_memory          -- atom table memory in bytes\n\
         #   binary_memory        -- binary heap memory in bytes\n\
         #   code_memory          -- code memory in bytes\n\
         #   ets_memory           -- ETS memory in bytes\n\
         #   loaded_module_count  -- number of loaded modules\n\
         #   truncated            -- whether the dump lacks =end\n\
         #   taints               -- verbatim Taints: line contents (NIFs /\n\
         #                           drivers with loaded native code), empty\n\
         #                           string when absent\n\
         #   scheduler_count      -- number of =scheduler:N sections\n\
         #   dirty_cpu_scheduler_count -- =dirty_cpu_scheduler:N count\n\
         #   dirty_io_scheduler_count  -- =dirty_io_scheduler:N count\n\
         #   dirty_cpu_run_queue  -- whether =dirty_cpu_run_queue is present\n\
         #   dirty_io_run_queue   -- whether =dirty_io_run_queue is present\n\
         #   allocator_count      -- number of =allocator:Name sections\n\
         #   timer_count          -- number of =timer:Pid sections\n\
         #   proc_stack_count     -- number of =proc_stack:Pid sections\n\
         #   fun_count            -- number of =fun sections\n\
         #   proc_heap_count      -- number of =proc_heap:Pid sections\n\
         #   proc_messages_count  -- number of =proc_messages:Pid sections\n\
         #   proc_dictionary_count -- number of =proc_dictionary:Pid sections\n\
         #   persistent_terms_present -- whether =persistent_terms is present\n\
         #   literals_present     -- whether =literals is present\n\
         #   binary_count         -- number of =binary:HexAddr sections\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-crashdump-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

/// Parse one tab-separated oracle output line from the probe.
///
/// The probe emits one line per fixture in the format:
///   fixture\tslogan\tsystem_version\tatom_count\tprocess_count\tport_count\t
///   ets_count\tno_dist\tvisible\thidden\tnot_connected\ttotal\tprocs_mem\t
///   sys_mem\tatom_mem\tbin_mem\tcode_mem\tets_mem\tmod_count\ttruncated
fn parse_crashdump_oracle_line(
    fixture_path: &Path,
    line: &str,
) -> Result<CrashdumpOracleEntry, String> {
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() < 36 {
        return Err(format!(
            "probe output for {} has {} fields, expected >=36: {line:?}",
            fixture_path.display(),
            parts.len()
        ));
    }

    let fixture = fixture_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    fn parse_i64_opt(s: &str) -> Option<i64> {
        if s == "-1" || s.is_empty() {
            None
        } else {
            s.parse().ok()
        }
    }
    fn parse_i64(s: &str) -> i64 {
        s.parse().unwrap_or(-1)
    }
    fn parse_bool(s: &str) -> bool {
        s == "true"
    }

    Ok(CrashdumpOracleEntry {
        fixture,
        slogan: parts[1].to_string(),
        system_version: parts[2].to_string(),
        atom_count: parse_i64(parts[3]),
        process_count: parse_i64(parts[4]),
        port_count: parse_i64(parts[5]),
        ets_table_count: parse_i64(parts[6]),
        no_distribution: parse_bool(parts[7]),
        visible_node_count: parse_i64(parts[8]),
        hidden_node_count: parse_i64(parts[9]),
        not_connected_count: parse_i64(parts[10]),
        total_memory: parse_i64_opt(parts[11]),
        processes_memory: parse_i64_opt(parts[12]),
        system_memory: parse_i64_opt(parts[13]),
        atom_memory: parse_i64_opt(parts[14]),
        binary_memory: parse_i64_opt(parts[15]),
        code_memory: parse_i64_opt(parts[16]),
        ets_memory: parse_i64_opt(parts[17]),
        loaded_module_count: parse_i64(parts[18]),
        truncated: parse_bool(parts[19]),
        taints: parts[20].to_string(),
        scheduler_count: parse_i64(parts[21]),
        dirty_cpu_scheduler_count: parse_i64(parts[22]),
        dirty_io_scheduler_count: parse_i64(parts[23]),
        dirty_cpu_run_queue: parse_bool(parts[24]),
        dirty_io_run_queue: parse_bool(parts[25]),
        allocator_count: parse_i64(parts[26]),
        timer_count: parse_i64(parts[27]),
        proc_stack_count: parse_i64(parts[28]),
        fun_count: parse_i64(parts[29]),
        proc_heap_count: parse_i64(parts[30]),
        proc_messages_count: parse_i64(parts[31]),
        proc_dictionary_count: parse_i64(parts[32]),
        persistent_terms_present: parse_bool(parts[33]),
        literals_present: parse_bool(parts[34]),
        binary_count: parse_i64(parts[35]),
    })
}

// ===========================================================================
// Gleam cache fixtures (rizer-gleam-cache real-fixture corpus)
// ===========================================================================
//
// Builds all five fixture .cache files from committed .gleam sources in
// tests/fixtures/. Each source file is copied into a fresh gleam project in
// a temp directory, built with `gleam build`, and the resulting .cache is
// copied back to tests/fixtures/.
//
// The five committed source files:
//   gleam_stdlib_option.gleam  -- minimal Option(a) type (Apache-2.0, from gleam-lang/stdlib)
//   gleam_stdlib_result.gleam  -- minimal Result(a, b) type (Apache-2.0, from gleam-lang/stdlib)
//   gleam_external.gleam       -- module with Erlang/JS @external functions
//   gleam_internal.gleam       -- module with @internal types and functions
//   gleam_records.gleam        -- module with record types and module constants
//
// The package name in the resulting .cache files reflects each xtask project
// name (e.g. rizer_fixture_option), not the original package. The fixture
// files retain their descriptive names (gleam_stdlib_option.cache etc.) to
// convey intent.
//
// Requires: `gleam` on PATH at version 1.15.x (mise-pinned).

/// Generate the rizer-gleam-cache real-fixture corpus.
///
/// Builds all five fixtures from the committed .gleam source files in
/// `crates/rizer-gleam-cache/tests/fixtures/`. Each source is compiled via a
/// fresh `gleam new` project in a temp directory; the resulting `.cache` file
/// is copied back. Requires `gleam` at the 1.15.x version pinned in
/// `mise.toml`.
pub fn gen_gleam_cache_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join("crates/rizer-gleam-cache/tests/fixtures");

    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    // Verify Gleam version is 1.15.x.
    let gleam_version_out = run_command(Command::new("gleam").arg("--version"), "gleam --version")?;
    let gleam_version_str = gleam_version_out.trim().to_string();
    if !gleam_version_str.starts_with("gleam 1.15") {
        return Err(format!(
            "expected Gleam 1.15.x but got '{gleam_version_str}'. \
             Set MISE_GLEAM_VERSION or run `mise install` to pin 1.15.0.",
        ));
    }
    eprintln!("gen-gleam-cache-fixtures: Gleam version: {gleam_version_str}");

    // -------------------------------------------------------------------
    // All five fixtures: built from committed .gleam source files.
    // -------------------------------------------------------------------
    // The .gleam source files are committed in tests/fixtures/. We copy
    // each into a fresh gleam project in /tmp, build it, and copy the
    // resulting .cache back.
    for (gleam_src, project_name, cache_name) in &[
        (
            "gleam_stdlib_option.gleam",
            "rizer_fixture_option",
            "gleam_stdlib_option.cache",
        ),
        (
            "gleam_stdlib_result.gleam",
            "rizer_fixture_result",
            "gleam_stdlib_result.cache",
        ),
        ("gleam_external.gleam", "extfixture", "gleam_external.cache"),
        ("gleam_internal.gleam", "intfixture", "gleam_internal.cache"),
        ("gleam_records.gleam", "recfixture", "gleam_records.cache"),
    ] {
        let src_gleam = fixtures_dest.join(gleam_src);
        if !src_gleam.exists() {
            return Err(format!(
                "source file {} not found; it should be committed in tests/fixtures/",
                src_gleam.display()
            ));
        }

        eprintln!("gen-gleam-cache-fixtures: building {project_name} ...");
        let cache_bytes = build_gleam_fixture_project(project_name, &src_gleam)?;
        let dest = fixtures_dest.join(cache_name);
        fs::write(&dest, &cache_bytes).map_err(|e| format!("writing {}: {e}", dest.display()))?;
        eprintln!(
            "gen-gleam-cache-fixtures: wrote {} ({} bytes)",
            dest.display(),
            cache_bytes.len()
        );
    }

    eprintln!(
        "gen-gleam-cache-fixtures: 5 fixtures written to {}",
        fixtures_dest.display()
    );
    Ok(())
}

// ===========================================================================
// Core Erlang oracle (rizer-core-erlang)
// ===========================================================================

/// Regenerate the rizer-core-erlang differential oracle.
///
/// For each curated `.erl` input in `oracles/core-erlang/inputs/`, drives
/// `oracles/core-erlang/probe.erl` (an escript) which compiles each module
/// via `compile:forms/2` with `[to_core, binary, no_copt]` and emits:
///   - `<name>.cmodule.etf.hex` -- hex-encoded `term_to_binary/1` of the c_module
///   - `<name>.core.txt`        -- `core_pp:format/1` of the c_module
///
/// See ADR 0008.
pub fn gen_core_erlang_oracle() -> Result<(), String> {
    let xtask = xtask_dir();
    let oracle_dir = xtask.join("oracles/core-erlang");
    let inputs_dir = oracle_dir.join("inputs");
    let outputs_dir = oracle_dir.join("outputs");
    let probe = oracle_dir.join("probe.erl");

    fs::create_dir_all(&outputs_dir).map_err(|e| format!("creating outputs dir: {e}"))?;

    if !probe.exists() {
        return Err(format!("probe not found: {}", probe.display()));
    }

    // Gather input .erl files.
    let mut inputs: Vec<String> = Vec::new();
    for entry in fs::read_dir(&inputs_dir)
        .map_err(|e| format!("reading inputs dir {}: {e}", inputs_dir.display()))?
    {
        let entry = entry.map_err(|e| format!("reading entry: {e}"))?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("erl") {
            inputs.push(path.to_str().unwrap().to_string());
        }
    }

    if inputs.is_empty() {
        return Err(format!("no .erl inputs found in {}", inputs_dir.display()));
    }
    inputs.sort();

    // Run the probe for each input.
    for input in &inputs {
        let stem = std::path::Path::new(input)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();

        eprintln!("gen-core-erlang-oracle: compiling {stem}...");

        let output = Command::new("escript")
            .arg(probe.as_os_str())
            .arg(input)
            .arg(outputs_dir.as_os_str())
            .output()
            .map_err(|e| format!("running escript for {stem}: {e}"))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            return Err(format!(
                "probe failed for {stem}\nstdout:\n{stdout}\nstderr:\n{stderr}"
            ));
        }

        eprintln!("gen-core-erlang-oracle: {stem} done");
    }

    eprintln!(
        "gen-core-erlang-oracle: {} fixtures written to {}",
        inputs.len(),
        outputs_dir.display()
    );
    Ok(())
}

/// Build a one-module gleam project in /tmp, copy the source file in as
/// `src/<project_name>.gleam`, run `gleam build`, and return the .cache bytes.
fn build_gleam_fixture_project(
    project_name: &str,
    source_path: &std::path::Path,
) -> Result<Vec<u8>, String> {
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;

    // `gleam new` the project.
    run_command(
        Command::new("gleam")
            .args(["new", project_name])
            .current_dir(tmpdir.path()),
        &format!("gleam new {project_name}"),
    )?;

    let project_dir = tmpdir.path().join(project_name);

    // Overwrite the main module with the committed source file.
    let src_dest = project_dir
        .join("src")
        .join(format!("{project_name}.gleam"));
    let source_content = fs::read_to_string(source_path)
        .map_err(|e| format!("reading source {}: {e}", source_path.display()))?;
    fs::write(&src_dest, &source_content)
        .map_err(|e| format!("writing {}: {e}", src_dest.display()))?;

    // `gleam build`.
    run_command(
        Command::new("gleam").arg("build").current_dir(&project_dir),
        &format!("gleam build ({project_name})"),
    )?;

    // Find and read the .cache artefact.
    let cache_path = project_dir
        .join("build/dev/erlang")
        .join(project_name)
        .join("_gleam_artefacts")
        .join(format!("{project_name}.cache"));

    fs::read(&cache_path).map_err(|e| format!("reading cache {}: {e}", cache_path.display()))
}

// ===========================================================================
// Trace-events fixtures (rizer-trace-events binary trace files)
// ===========================================================================
//
// Generates the four committed binary trace files by spinning up an ephemeral
// OTP node with `-noshell -no_epmd`, running a known trace scenario via
// `dbg:tracer(port, dbg:trace_port(file, _))`, and copying the result.

const TRACE_EVENTS_FIXTURE_DIR_REL: &str = "crates/rizer-trace-events/tests/fixtures";

/// Erlang escript source that generates a single trace fixture.
/// The first argument selects which scenario to run; the second is the output
/// file path.
// The escript uses -sname to start a named node so the recorded
// pids carry non-zero creation, matching the typical real-world
// scenario where trace recordings come from distributed nodes.
// Non-distributed (creation=0) recordings are now accepted (ADR
// 0012); -sname is retained because it produces fixtures more
// representative of typical production traces.
const TRACE_EVENTS_GEN_ERL: &str = r#"#!/usr/bin/env escript
%%! -noshell -sname rizer_trace_gen
main([Scenario, OutFile]) ->
    dbg:start(),
    Port = dbg:trace_port(file, OutFile),
    {ok, _} = dbg:tracer(port, Port),
    run(list_to_atom(Scenario), OutFile),
    dbg:stop(),
    timer:sleep(200),
    ok.

run(basic_procs, _OutFile) ->
    dbg:p(all, [procs]),
    Parent = self(),
    C1 = spawn(fun() ->
        register(child_one, self()),
        link(Parent),
        receive done -> ok end
    end),
    C2 = spawn(fun() ->
        receive done -> ok end
    end),
    timer:sleep(50),
    C1 ! done,
    C2 ! done,
    timer:sleep(50),
    dbg:p(all, clear);

run(call_return, _OutFile) ->
    code:ensure_loaded(lists),
    dbg:p(all, [call, return_to]),
    %% return_trace: produces call + return_from + return_to events
    dbg:tpl(lists, seq, [{'_', [], [{return_trace}]}]),
    %% exception_trace: produces call + exception_from when the function raises
    dbg:tpl(lists, nth, [{'_', [], [{exception_trace}]}]),
    _R = lists:seq(1, 3),
    catch lists:nth(999, [a, b, c]),
    timer:sleep(50),
    dbg:p(all, clear),
    dbg:ctpl(lists, seq),
    dbg:ctpl(lists, nth);

run(gc_events, _OutFile) ->
    dbg:p(all, [garbage_collection]),
    Pid = spawn(fun() ->
        _Big = lists:duplicate(100000, element),
        erlang:garbage_collect(),
        timer:sleep(50)
    end),
    timer:sleep(200),
    _ = Pid,
    dbg:p(all, clear);

run(send_recv, _OutFile) ->
    dbg:p(all, [send, 'receive', timestamp]),
    Parent = self(),
    Worker = spawn(fun() ->
        receive {ping, From} -> From ! pong end
    end),
    Worker ! {ping, Parent},
    receive pong -> ok end,
    timer:sleep(50),
    dbg:p(all, clear).
"#;

/// Generate all four trace-events fixture files.
pub fn gen_trace_events_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(TRACE_EVENTS_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;

    // Write the escript source to a temp file.
    let script_path = tmpdir.path().join("gen_trace_fixtures.erl");
    fs::write(&script_path, TRACE_EVENTS_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    let scenarios: &[(&str, &str)] = &[
        ("basic_procs", "basic-procs.trc"),
        ("call_return", "call-return.trc"),
        ("gc_events", "gc-events.trc"),
        ("send_recv", "send-recv.trc"),
    ];

    for (scenario, filename) in scenarios {
        eprintln!("gen-trace-events-fixtures: generating {filename} ...");
        let dest = fixtures_dest.join(filename);
        let dest_str = dest
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 dest path: {:?}", dest))?
            .to_string();

        let status = Command::new("escript")
            .arg(&script_path)
            .arg(scenario)
            .arg(&dest_str)
            .current_dir(tmpdir.path())
            .status()
            .map_err(|e| format!("spawning escript for {scenario}: {e}"))?;
        if !status.success() {
            return Err(format!(
                "escript exited non-zero for scenario {scenario} (exit {})",
                status.code().unwrap_or(-1)
            ));
        }

        if !dest.exists() {
            return Err(format!(
                "escript did not produce fixture at {}",
                dest.display()
            ));
        }
        eprintln!("  wrote {}", dest.display());
    }

    eprintln!(
        "gen-trace-events-fixtures: wrote {} fixtures to {} (OTP {release})",
        scenarios.len(),
        fixtures_dest.display()
    );
    Ok(())
}

// ===========================================================================
// Trace-events oracle (rizer-trace-events differential oracle)
// ===========================================================================

const TRACE_EVENTS_PROBE_REL: &str = "oracles/trace-events/probe.erl";
const TRACE_EVENTS_ORACLE_REL: &str =
    "../rizer-trace-events/tests/fixtures/trace_events_oracle.toml";
// Note: TRACE_EVENTS_ORACLE_REL is joined to xtask_dir (crates/xtask/), so the
// resolved path is crates/rizer-trace-events/tests/fixtures/trace_events_oracle.toml.
const TRACE_EVENTS_FIXTURE_NAMES: &[&str] = &[
    "basic-procs.trc",
    "call-return.trc",
    "gc-events.trc",
    "send-recv.trc",
];

#[derive(Serialize)]
struct TraceEventsOracleEntry {
    fixture: String,
    frame_count: u64,
    drop_frame_count: u64,
    event_tags: Vec<String>,
    has_timestamps: bool,
}

/// Regenerate the trace-events differential oracle.
pub fn gen_trace_events_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dir = workspace_root.join(TRACE_EVENTS_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(TRACE_EVENTS_PROBE_REL);
    let output = xtask_dir.join(TRACE_EVENTS_ORACLE_REL);

    if !probe.exists() {
        return Err(format!(
            "probe not found at {}; create it first",
            probe.display()
        ));
    }

    let release = otp_release()?;

    let fixture_paths: Vec<PathBuf> = TRACE_EVENTS_FIXTURE_NAMES
        .iter()
        .filter_map(|name| {
            let p = fixtures_dir.join(name);
            if p.exists() {
                Some(p)
            } else {
                eprintln!("gen-trace-events-oracle: skipping missing fixture {name}");
                None
            }
        })
        .collect();

    if fixture_paths.is_empty() {
        return Err(
            "no trace-events fixtures found; run gen-trace-events-fixtures first".to_string(),
        );
    }

    let stdin_lines: Vec<String> = fixture_paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {:?}", p))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<TraceEventsOracleEntry> = fixture_paths
        .iter()
        .zip(&lines)
        .map(|(fixture_path, line)| parse_trace_events_oracle_line(fixture_path, line))
        .collect::<Result<_, String>>()?;

    let header = format!(
        "# trace_events_oracle.toml -- committed differential oracle for rizer-trace-events\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-trace-events-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/trace-events/probe.erl\n\
         # Fixtures:    crates/rizer-trace-events/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   fixture           -- fixture filename\n\
         #   frame_count       -- total frames in the file\n\
         #   drop_frame_count  -- number of Op==1 or in-band drop frames\n\
         #   event_tags        -- sorted list of distinct trace tag names seen\n\
         #   has_timestamps    -- true if any event carried a timestamp\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-trace-events-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

/// Parse one tab-separated oracle output line from the probe.
///
/// The probe emits one line per fixture in the format:
///   fixture\tframe_count\tdrop_frame_count\ttags_csv\thas_timestamps
fn parse_trace_events_oracle_line(
    fixture_path: &Path,
    line: &str,
) -> Result<TraceEventsOracleEntry, String> {
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() < 5 {
        return Err(format!(
            "probe output for {} has {} fields, expected >=5: {line:?}",
            fixture_path.display(),
            parts.len()
        ));
    }

    let fixture = fixture_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    let frame_count: u64 = parts[1]
        .parse()
        .map_err(|e| format!("frame_count parse error for {fixture}: {e}"))?;
    let drop_frame_count: u64 = parts[2]
        .parse()
        .map_err(|e| format!("drop_frame_count parse error for {fixture}: {e}"))?;

    let mut event_tags: Vec<String> = if parts[3].is_empty() {
        vec![]
    } else {
        parts[3].split(',').map(|s| s.to_string()).collect()
    };
    event_tags.sort();
    event_tags.dedup();

    let has_timestamps: bool = parts[4].trim() == "true";

    Ok(TraceEventsOracleEntry {
        fixture,
        frame_count,
        drop_frame_count,
        event_tags,
        has_timestamps,
    })
}

// ===========================================================================
// DETS fixtures + oracle (rizer-dets differential oracle)
// ===========================================================================
//
// Two commands, one consumer-facing flow:
//
//   gen-dets-fixtures -- runs `erl -noshell` to produce three .dets files
//                         (set, bag, duplicate_bag) under
//                         crates/rizer-dets/tests/fixtures/.
//   gen-dets-oracle   -- runs oracles/dets/probe.erl over those fixtures
//                         and writes dets_oracle.toml.
//
// Each fixture is built from a small deterministic dataset so the oracle
// regenerates byte-identically on the pinned OTP toolchain. The probe
// emits per-fixture: type, keypos, no_objects, no_keys, and a sorted list
// of `term_to_binary(Object)` hex strings. The Rust side encodes its own
// decoded objects via rizer_etf::encode_with_prefix and asserts the sorted
// hex sequences match. See ADR 0008.

const DETS_FIXTURE_DIR_REL: &str = "crates/rizer-dets/tests/fixtures";
const DETS_PROBE_REL: &str = "oracles/dets/probe.erl";
const DETS_ORACLE_REL: &str = "../rizer-dets/tests/fixtures/dets_oracle.toml";
const DETS_FIXTURE_NAMES: &[&str] = &[
    "set-typical.dets",
    "bag-typical.dets",
    "duplicate-bag-typical.dets",
];

/// Erlang escript source that produces one fixture .dets file per
/// invocation. Argv[0] selects the scenario; argv[1] is the output path.
const DETS_GEN_ERL: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Scenario, OutFile]) ->
    %% dets reuses the file in place; remove any prior fixture so output is
    %% byte-deterministic across regeneration.
    case file:delete(OutFile) of
        ok -> ok;
        {error, enoent} -> ok
    end,
    Tab = make_ref(),
    {Type, Entries} = scenario(list_to_atom(Scenario)),
    {ok, Tab} = dets:open_file(Tab, [{file, OutFile}, {type, Type},
                                      {keypos, 1}]),
    ok = dets:insert(Tab, Entries),
    ok = dets:close(Tab),
    ok.

scenario(set_typical) ->
    {set, [
        {1, alpha, [a, b, c]},
        {2, beta, []},
        {3, gamma, [d]},
        {4, delta, [{nested, "value"}]},
        {5, epsilon, 12345},
        {6, zeta, <<"binary payload">>},
        {7, eta, #{k1 => v1, k2 => v2}},
        {8, theta, 3.14159},
        {9, iota, true},
        {10, kappa, undefined},
        {key_atom, lambda, "string content"},
        {<<"key_bin">>, mu, false},
        {{compound, key}, nu, [1, 2, 3]},
        {-1, xi, 1000000000000},
        {0, omicron, []}
    ]};

scenario(bag_typical) ->
    {bag, [
        {one, alpha},
        {one, beta},
        {one, gamma},
        {two, alpha},
        {two, beta},
        {three, only},
        {four, a},
        {four, b}
    ]};

scenario(duplicate_bag_typical) ->
    {duplicate_bag, [
        {key1, value_a},
        {key1, value_a},
        {key1, value_b},
        {key2, only_one},
        {key3, dupe},
        {key3, dupe},
        {key3, dupe}
    ]}.
"#;

/// Generate all three DETS fixture files.
pub fn gen_dets_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(DETS_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;

    let script_path = tmpdir.path().join("gen_dets_fixtures.erl");
    fs::write(&script_path, DETS_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    let scenarios: &[(&str, &str)] = &[
        ("set_typical", "set-typical.dets"),
        ("bag_typical", "bag-typical.dets"),
        ("duplicate_bag_typical", "duplicate-bag-typical.dets"),
    ];

    for (scenario, filename) in scenarios {
        eprintln!("gen-dets-fixtures: generating {filename} ...");
        let dest = fixtures_dest.join(filename);
        let dest_str = dest
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 dest path: {:?}", dest))?
            .to_string();

        let status = Command::new("escript")
            .arg(&script_path)
            .arg(scenario)
            .arg(&dest_str)
            .current_dir(tmpdir.path())
            .status()
            .map_err(|e| format!("spawning escript for {scenario}: {e}"))?;
        if !status.success() {
            return Err(format!(
                "escript exited non-zero for scenario {scenario} (exit {})",
                status.code().unwrap_or(-1)
            ));
        }
        if !dest.exists() {
            return Err(format!(
                "escript did not produce fixture at {}",
                dest.display()
            ));
        }
        eprintln!("  wrote {}", dest.display());
    }

    eprintln!(
        "gen-dets-fixtures: wrote {} fixtures to {} (OTP {release})",
        scenarios.len(),
        fixtures_dest.display()
    );
    Ok(())
}

#[derive(Serialize)]
struct DetsOracleEntry {
    fixture: String,
    table_type: String,
    keypos: u32,
    no_objects: u32,
    no_keys: u32,
    /// term_to_binary(Object) for each active object, hex-encoded,
    /// sorted lexicographically.
    objects_hex: Vec<String>,
}

/// Regenerate the rizer-dets differential oracle.
pub fn gen_dets_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dir = workspace_root.join(DETS_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(DETS_PROBE_REL);
    let output = xtask_dir.join(DETS_ORACLE_REL);

    if !probe.exists() {
        return Err(format!(
            "probe not found at {}; create it first",
            probe.display()
        ));
    }

    let release = otp_release()?;

    let fixture_paths: Vec<PathBuf> = DETS_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name))
        .collect();

    for path in &fixture_paths {
        if !path.exists() {
            return Err(format!(
                "DETS fixture {} missing; run `cargo xtask gen-dets-fixtures` first",
                path.display()
            ));
        }
    }

    let stdin_lines: Vec<String> = fixture_paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {:?}", p))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<DetsOracleEntry> = fixture_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_dets_oracle_line(p, line))
        .collect::<Result<_, String>>()?;

    let header = format!(
        "# dets_oracle.toml -- committed differential oracle for rizer-dets\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-dets-fixtures\n\
         #   cargo xtask gen-dets-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/dets/probe.erl\n\
         # Fixtures:    crates/rizer-dets/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   fixture     -- fixture filename\n\
         #   table_type  -- \"set\" / \"bag\" / \"duplicate_bag\"\n\
         #   keypos      -- 1-indexed key position within stored tuples\n\
         #   no_objects  -- header.size value\n\
         #   no_keys     -- header.no_keys value\n\
         #   objects_hex -- term_to_binary(Object) per object, hex-encoded,\n\
         #                  sorted lexicographically. Rust encodes its own\n\
         #                  decoded objects via rizer_etf::encode_with_prefix\n\
         #                  and asserts the sorted hex sequences match.\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-dets-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

/// Parse one tab-separated oracle line:
///   fixture\ttype\tkeypos\tno_objects\tno_keys\thex1,hex2,...
fn parse_dets_oracle_line(fixture_path: &Path, line: &str) -> Result<DetsOracleEntry, String> {
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() < 6 {
        return Err(format!(
            "probe output for {} has {} fields, expected >=6: {line:?}",
            fixture_path.display(),
            parts.len()
        ));
    }
    if let Some(rest) = parts[1].strip_prefix("error:") {
        return Err(format!(
            "probe error for {}: {}",
            fixture_path.display(),
            rest.trim()
        ));
    }

    let fixture = fixture_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    let table_type = parts[1].to_string();
    let keypos: u32 = parts[2]
        .parse()
        .map_err(|e| format!("keypos parse error for {fixture}: {e}"))?;
    let no_objects: u32 = parts[3]
        .parse()
        .map_err(|e| format!("no_objects parse error for {fixture}: {e}"))?;
    let no_keys: u32 = parts[4]
        .parse()
        .map_err(|e| format!("no_keys parse error for {fixture}: {e}"))?;

    let mut objects_hex: Vec<String> = if parts[5].is_empty() {
        vec![]
    } else {
        parts[5].split(',').map(|s| s.trim().to_string()).collect()
    };
    // Probe emits sorted; re-sort defensively so a future probe-side
    // ordering change does not silently break the test.
    objects_hex.sort();

    Ok(DetsOracleEntry {
        fixture,
        table_type,
        keypos,
        no_objects,
        no_keys,
        objects_hex,
    })
}

// ===========================================================================
// disk_log fixtures + oracle (rizer-disk-log differential oracle)
// ===========================================================================
//
// Two commands:
//
//   gen-disk-log-fixtures -- runs `erl -noshell` to produce four fixtures:
//                            halt-typical.log, mnesia-dcl-typical.DCL,
//                            wrap-typical.1 / wrap-typical.idx /
//                            wrap-typical.siz. (.idx and .siz are produced
//                            as part of the wrap-log fixture.)
//   gen-disk-log-oracle   -- runs oracles/disk-log/probe.erl over every
//                            fixture and writes disk_log_oracle.toml.
//
// Probe output schemas vary by extension; see oracles/disk-log/probe.erl.

const DISK_LOG_FIXTURE_DIR_REL: &str = "crates/rizer-disk-log/tests/fixtures";
const DISK_LOG_PROBE_REL: &str = "oracles/disk-log/probe.erl";
const DISK_LOG_ORACLE_REL: &str = "../rizer-disk-log/tests/fixtures/disk_log_oracle.toml";

/// Fixture filenames in deterministic order. The probe consumes
/// the same list so each oracle entry's per-fixture index lines
/// up with the input.
const DISK_LOG_FIXTURE_NAMES: &[&str] = &[
    "halt-typical.log",
    "mnesia-dcl-typical.DCL",
    // All three wrap-log segments are oracle-covered so wrap-roll
    // behaviour (segment 1 -> 2 -> 3) is pinned per-segment, not
    // only on the first.
    "wrap-typical.1",
    "wrap-typical.2",
    "wrap-typical.3",
    "wrap-typical.idx",
    "wrap-typical.siz",
];

/// Erlang escript source that produces the fixtures. argv[0]
/// selects the scenario; argv[1] is the destination directory.
const DISK_LOG_GEN_ERL: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Scenario, DestDir]) ->
    run(list_to_atom(Scenario), DestDir),
    ok.

run(halt_typical, DestDir) ->
    Path = filename:join(DestDir, "halt-typical.log"),
    delete_if_exists(Path),
    Name = halt_log,
    {ok, Name} = disk_log:open([
        {name, Name}, {file, Path},
        {type, halt}, {format, internal}
    ]),
    Entries = [
        {hello, world},
        42,
        [1, 2, 3, 4, 5],
        #{key => value, count => 7},
        {nested, {tuple, with, atoms}, []},
        <<"binary payload">>,
        true,
        {'$tagged', 1.5},
        large_atom,
        {ok, [a, b, c]}
    ],
    [ok = disk_log:log(Name, E) || E <- Entries],
    ok = disk_log:close(Name);

run(mnesia_dcl_typical, DestDir) ->
    %% A mnesia .DCL file is a standard internal-format halt-log.
    %% Synthesise the contents directly without a running mnesia
    %% so the fixture is deterministic.
    Path = filename:join(DestDir, "mnesia-dcl-typical.DCL"),
    delete_if_exists(Path),
    Name = dcl_log,
    {ok, Name} = disk_log:open([
        {name, Name}, {file, Path},
        {type, halt}, {format, internal}
    ]),
    %% Header term mirrors mnesia's #log_header{} record shape.
    Header = {log_header, dcl_log, "1.2", '4.20.4', node(), {1700,0,0}},
    ok = disk_log:log(Name, Header),
    Commits = [
        {{accounts, 1}, {1, "Alice", 100}, write},
        {{accounts, 2}, {2, "Bob",   200}, write},
        {{accounts, 1}, undefined,         delete},
        {{accounts, 3}, {3, "Carol", 300}, write}
    ],
    [ok = disk_log:log(Name, E) || E <- Commits],
    ok = disk_log:close(Name);

run(wrap_typical, DestDir) ->
    Base = filename:join(DestDir, "wrap-typical"),
    %% Clean any prior wrap-log files.
    [delete_if_exists(P)
     || P <- filelib:wildcard(Base ++ "*")],
    Name = wrap_log,
    %% 3 segments x 512 bytes each.
    {ok, Name} = disk_log:open([
        {name, Name}, {file, Base},
        {type, wrap}, {format, internal},
        {size, {512, 3}}
    ]),
    %% Log enough small entries to fill segment 1 and roll into 2.
    Entries = [{wrap_entry, N, lists:duplicate(20, $x)}
               || N <- lists:seq(1, 25)],
    [ok = disk_log:log(Name, E) || E <- Entries],
    ok = disk_log:close(Name).

delete_if_exists(Path) ->
    case file:delete(Path) of
        ok -> ok;
        {error, enoent} -> ok
    end.
"#;

/// Generate all disk_log fixture files.
pub fn gen_disk_log_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(DISK_LOG_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;

    let script_path = tmpdir.path().join("gen_disk_log_fixtures.erl");
    fs::write(&script_path, DISK_LOG_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    let dest_str = fixtures_dest
        .to_str()
        .ok_or_else(|| format!("non-UTF-8 dest path: {:?}", fixtures_dest))?
        .to_string();

    let scenarios = ["halt_typical", "mnesia_dcl_typical", "wrap_typical"];
    for scenario in &scenarios {
        eprintln!("gen-disk-log-fixtures: generating {scenario} ...");
        let status = Command::new("escript")
            .arg(&script_path)
            .arg(scenario)
            .arg(&dest_str)
            .current_dir(tmpdir.path())
            .status()
            .map_err(|e| format!("spawning escript for {scenario}: {e}"))?;
        if !status.success() {
            return Err(format!(
                "escript exited non-zero for scenario {scenario} (exit {})",
                status.code().unwrap_or(-1)
            ));
        }
    }

    eprintln!(
        "gen-disk-log-fixtures: wrote fixtures to {} (OTP {release})",
        fixtures_dest.display()
    );
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum DiskLogOracleEntry {
    #[serde(rename = "log")]
    Log {
        fixture: String,
        status: String,
        entry_count: u32,
        entries_hex: Vec<String>,
    },
    #[serde(rename = "idx")]
    Idx {
        fixture: String,
        version: u8,
        cur_file: u32,
        file_counters: Vec<u64>,
    },
    #[serde(rename = "siz")]
    Siz {
        fixture: String,
        version: u8,
        max_size: u64,
        max_files: u32,
    },
}

/// Regenerate the rizer-disk-log differential oracle.
pub fn gen_disk_log_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dir = workspace_root.join(DISK_LOG_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(DISK_LOG_PROBE_REL);
    let output = xtask_dir.join(DISK_LOG_ORACLE_REL);

    if !probe.exists() {
        return Err(format!(
            "probe not found at {}; create it first",
            probe.display()
        ));
    }

    let release = otp_release()?;

    let fixture_paths: Vec<PathBuf> = DISK_LOG_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name))
        .collect();

    for path in &fixture_paths {
        if !path.exists() {
            return Err(format!(
                "disk_log fixture {} missing; run `cargo xtask gen-disk-log-fixtures` first",
                path.display()
            ));
        }
    }

    let stdin_lines: Vec<String> = fixture_paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {:?}", p))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<DiskLogOracleEntry> = fixture_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_disk_log_oracle_line(p, line))
        .collect::<Result<_, String>>()?;

    let header = format!(
        "# disk_log_oracle.toml -- committed differential oracle for rizer-disk-log\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-disk-log-fixtures\n\
         #   cargo xtask gen-disk-log-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/disk-log/probe.erl\n\
         # Fixtures:    crates/rizer-disk-log/tests/fixtures/\n\
         #\n\
         # Schema is per-entry-tagged via `kind`:\n\
         #   kind = \"log\"  -- segment file (halt or wrap segment); fields:\n\
         #     fixture, status (\"closed\" / \"opened\"), entry_count,\n\
         #     entries_hex (term_to_binary(Term) per entry, hex, sorted lex).\n\
         #   kind = \"idx\"  -- wrap-log index sidecar; fields:\n\
         #     fixture, version (0/1/2), cur_file, file_counters.\n\
         #   kind = \"siz\"  -- wrap-log size sidecar; fields:\n\
         #     fixture, version (1/2), max_size, max_files.\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-disk-log-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

fn parse_disk_log_oracle_line(
    fixture_path: &Path,
    line: &str,
) -> Result<DiskLogOracleEntry, String> {
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "probe output for {} too short: {line:?}",
            fixture_path.display()
        ));
    }
    if let Some(rest) = parts[1].strip_prefix("error:") {
        return Err(format!(
            "probe error for {}: {}",
            fixture_path.display(),
            rest.trim()
        ));
    }
    let fixture = fixture_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    match parts[1] {
        "log" if parts.len() >= 5 => {
            let status = parts[2].to_string();
            let entry_count: u32 = parts[3]
                .parse()
                .map_err(|e| format!("entry_count parse for {fixture}: {e}"))?;
            let mut entries_hex: Vec<String> = if parts[4].is_empty() {
                vec![]
            } else {
                parts[4].split(',').map(|s| s.trim().to_string()).collect()
            };
            entries_hex.sort();
            Ok(DiskLogOracleEntry::Log {
                fixture,
                status,
                entry_count,
                entries_hex,
            })
        }
        "idx" if parts.len() >= 5 => {
            let version: u8 = parts[2]
                .parse()
                .map_err(|e| format!("idx version for {fixture}: {e}"))?;
            let cur_file: u32 = parts[3]
                .parse()
                .map_err(|e| format!("idx cur_file for {fixture}: {e}"))?;
            let file_counters: Vec<u64> = if parts[4].is_empty() {
                vec![]
            } else {
                parts[4]
                    .split(',')
                    .map(|s| {
                        s.trim()
                            .parse::<u64>()
                            .map_err(|e| format!("idx counter for {fixture}: {e}"))
                    })
                    .collect::<Result<_, _>>()?
            };
            Ok(DiskLogOracleEntry::Idx {
                fixture,
                version,
                cur_file,
                file_counters,
            })
        }
        "siz" if parts.len() >= 5 => {
            let version: u8 = parts[2]
                .parse()
                .map_err(|e| format!("siz version for {fixture}: {e}"))?;
            let max_size: u64 = parts[3]
                .parse()
                .map_err(|e| format!("siz max_size for {fixture}: {e}"))?;
            let max_files: u32 = parts[4]
                .parse()
                .map_err(|e| format!("siz max_files for {fixture}: {e}"))?;
            Ok(DiskLogOracleEntry::Siz {
                fixture,
                version,
                max_size,
                max_files,
            })
        }
        kind => Err(format!(
            "unrecognised oracle line kind {kind:?} for {}: {line:?}",
            fixture_path.display()
        )),
    }
}

// ===========================================================================
// mnesia fixtures + oracle (rizer-mnesia differential oracle)
// ===========================================================================
//
// Two commands:
//
//   gen-mnesia-fixtures -- runs `erl -noshell` to produce four mnesia data
//                          directories under
//                          crates/rizer-mnesia/tests/fixtures/:
//                            schema-only/ (two tables, no inserts)
//                            disc-copies-typical/ (DCD via ets2dcd + DCL)
//                            disc-only-typical/ (DETS-backed table)
//                            bag-typical/ (bag-typed disc_copies)
//   gen-mnesia-oracle   -- runs oracles/mnesia/probe.erl against each
//                          fixture directory and writes mnesia_oracle.toml.

const MNESIA_FIXTURE_DIR_REL: &str = "crates/rizer-mnesia/tests/fixtures";
const MNESIA_PROBE_REL: &str = "oracles/mnesia/probe.erl";
const MNESIA_ORACLE_REL: &str = "../rizer-mnesia/tests/fixtures/mnesia_oracle.toml";

const MNESIA_FIXTURE_NAMES: &[&str] = &[
    "schema-only",
    "disc-copies-typical",
    "disc-only-typical",
    "bag-typical",
];

/// Erlang escript that produces one mnesia fixture directory per
/// invocation. argv[0] selects the scenario; argv[1] is the
/// destination directory (cleared by the caller before this runs).
const MNESIA_GEN_ERL: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Scenario, DestDir]) ->
    application:load(mnesia),
    application:set_env(mnesia, dir, DestDir),
    %% Raise the auto-promotion thresholds so a final dump_log
    %% does not also trigger ets2dcd (which rewrites DCD from
    %% the ETS view and *deletes* the DCL). Without this,
    %% disc_copies fixtures end up with all records consolidated
    %% into the DCD and no DCL on disk -- and the differential
    %% oracle never exercises the real DCL decode path.
    application:set_env(mnesia, dump_log_loaded_threshold, 1000000),
    application:set_env(mnesia, dump_log_write_threshold, 1000000),
    run(list_to_atom(Scenario), DestDir),
    ok.

run(schema_only, _DestDir) ->
    ok = mnesia:create_schema([node()]),
    ok = mnesia:start(),
    {atomic, ok} = mnesia:create_table(memcache, [
        {type, set},
        {ram_copies, [node()]},
        {attributes, [k, v]}
    ]),
    {atomic, ok} = mnesia:create_table(audit_trail, [
        {type, set},
        {disc_copies, [node()]},
        {attributes, [seq, who, what]}
    ]),
    %% No inserts: stop should leave schema.DAT plus an empty
    %% audit_trail.DCD/DCL pair (8-byte file headers only).
    mnesia:stop();

run(disc_copies_typical, _DestDir) ->
    ok = mnesia:create_schema([node()]),
    ok = mnesia:start(),
    {atomic, ok} = mnesia:create_table(accounts, [
        {type, set},
        {disc_copies, [node()]},
        {attributes, [id, name, balance]}
    ]),
    %% First batch: 5 writes -> populate ETS, then ets2dcd
    %% snapshots them into accounts.DCD.
    [ok = mnesia:dirty_write({accounts, N,
                              lists:flatten(io_lib:format("user~b", [N])),
                              N * 100})
     || N <- lists:seq(1, 5)],
    ok = mnesia_log:ets2dcd(accounts),
    %% Second batch: more writes + a delete. dump_log/0 then
    %% drains LATEST.LOG into accounts.DCL; with the auto-promote
    %% thresholds raised at the top of main/1, dump_log does not
    %% also trigger ets2dcd, so the DCL persists on disk after
    %% mnesia:stop().
    [ok = mnesia:dirty_write({accounts, N,
                              lists:flatten(io_lib:format("user~b", [N])),
                              N * 200})
     || N <- lists:seq(6, 10)],
    ok = mnesia:dirty_delete({accounts, 3}),
    %% (update_counter and clear_table op-shapes are exercised in
    %% rizer-mnesia's unit tests via synthesised DCLs; mnesia's
    %% dirty_update_counter requires a counter at record slot 3,
    %% which the accounts schema does not match.)
    mnesia:dump_log(),
    mnesia:stop();

run(disc_only_typical, _DestDir) ->
    ok = mnesia:create_schema([node()]),
    ok = mnesia:start(),
    {atomic, ok} = mnesia:create_table(blobs, [
        {type, set},
        {disc_only_copies, [node()]},
        {attributes, [k, v]}
    ]),
    [ok = mnesia:dirty_write({blobs, K,
                              list_to_binary(io_lib:format("blob-~b", [K]))})
     || K <- lists:seq(1, 8)],
    mnesia:stop();

run(bag_typical, _DestDir) ->
    ok = mnesia:create_schema([node()]),
    ok = mnesia:start(),
    {atomic, ok} = mnesia:create_table(tags, [
        {type, bag},
        {disc_copies, [node()]},
        {attributes, [resource, label]}
    ]),
    %% First batch (snapshot to DCD).
    [ok = mnesia:dirty_write({tags, R, L})
     || R <- [alpha, beta, gamma],
        L <- [red, green, blue]],
    ok = mnesia_log:ets2dcd(tags),
    %% Second batch (lands in DCL): more writes + a delete_object.
    ok = mnesia:dirty_write({tags, alpha, gold}),
    ok = mnesia:dirty_write({tags, delta, silver}),
    ok = mnesia:dirty_delete_object({tags, beta, green}),
    mnesia:dump_log(),
    mnesia:stop().
"#;

/// Generate all mnesia fixture directories.
pub fn gen_mnesia_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(MNESIA_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;

    let script_path = tmpdir.path().join("gen_mnesia_fixtures.erl");
    fs::write(&script_path, MNESIA_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    let scenarios: &[(&str, &str)] = &[
        ("schema_only", "schema-only"),
        ("disc_copies_typical", "disc-copies-typical"),
        ("disc_only_typical", "disc-only-typical"),
        ("bag_typical", "bag-typical"),
    ];

    for (scenario, dirname) in scenarios {
        let dest = fixtures_dest.join(dirname);
        if dest.exists() {
            fs::remove_dir_all(&dest)
                .map_err(|e| format!("removing prior {}: {e}", dest.display()))?;
        }
        fs::create_dir_all(&dest).map_err(|e| format!("creating {}: {e}", dest.display()))?;
        let dest_str = dest
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 dest path: {dest:?}"))?
            .to_string();
        eprintln!("gen-mnesia-fixtures: generating {scenario} -> {dirname} ...");
        let status = Command::new("escript")
            .arg(&script_path)
            .arg(scenario)
            .arg(&dest_str)
            .current_dir(tmpdir.path())
            .status()
            .map_err(|e| format!("spawning escript for {scenario}: {e}"))?;
        if !status.success() {
            return Err(format!(
                "escript exited non-zero for scenario {scenario} (exit {})",
                status.code().unwrap_or(-1)
            ));
        }
    }

    eprintln!(
        "gen-mnesia-fixtures: wrote {count} directories to {} (OTP {release})",
        fixtures_dest.display(),
        count = scenarios.len()
    );
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum MnesiaOracleEntry {
    #[serde(rename = "table")]
    Table {
        fixture: String,
        table: String,
        table_type: String,
        storage: String,
        records_hex: Vec<String>,
    },
    #[serde(rename = "dir")]
    Dir {
        fixture: String,
        table_count: u32,
        files: Vec<String>,
    },
}

/// Regenerate the rizer-mnesia differential oracle.
pub fn gen_mnesia_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dir = workspace_root.join(MNESIA_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(MNESIA_PROBE_REL);
    let output = xtask_dir.join(MNESIA_ORACLE_REL);

    if !probe.exists() {
        return Err(format!(
            "probe not found at {}; create it first",
            probe.display()
        ));
    }

    let release = otp_release()?;

    let fixture_paths: Vec<PathBuf> = MNESIA_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name))
        .collect();

    for path in &fixture_paths {
        if !path.exists() {
            return Err(format!(
                "mnesia fixture {} missing; run `cargo xtask gen-mnesia-fixtures` first",
                path.display()
            ));
        }
    }

    let stdin_lines: Vec<String> = fixture_paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {p:?}"))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);

    // The probe emits a variable number of lines per directory
    // (one per table plus a directory-summary line). We use the
    // open-ended runner here.
    let stdout = run_probe_open(probe_cmd, &stdin_lines)?;

    let entries: Vec<MnesiaOracleEntry> = parse_mnesia_oracle_lines(&stdout)?;

    let header = format!(
        "# mnesia_oracle.toml -- committed differential oracle for rizer-mnesia\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-mnesia-fixtures\n\
         #   cargo xtask gen-mnesia-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/mnesia/probe.erl\n\
         # Fixtures:    crates/rizer-mnesia/tests/fixtures/\n\
         #\n\
         # Schema is per-entry-tagged via `kind`:\n\
         #   kind = \"table\" -- one per (fixture, table); fields:\n\
         #     fixture, table, table_type, storage,\n\
         #     records_hex (term_to_binary per record, hex, sorted lex).\n\
         #   kind = \"dir\"   -- one per fixture; fields:\n\
         #     fixture, table_count, files (sorted basenames).\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-mnesia-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

/// Variant of `run_probe` that does not enforce a 1:1 line ratio.
/// The mnesia probe emits a variable number of lines per directory.
fn run_probe_open(mut cmd: Command, stdin_lines: &[String]) -> Result<Vec<String>, String> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("spawning probe: {e}"))?;
    {
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| "probe stdin not piped".to_string())?;
        for line in stdin_lines {
            writeln!(stdin, "{line}").map_err(|e| format!("writing to probe stdin: {e}"))?;
        }
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("waiting for probe: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("probe exited non-zero: {}", stderr.trim()));
    }
    let stdout =
        String::from_utf8(out.stdout).map_err(|e| format!("probe output not UTF-8: {e}"))?;
    Ok(stdout
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.to_string())
        .collect())
}

fn parse_mnesia_oracle_lines(lines: &[String]) -> Result<Vec<MnesiaOracleEntry>, String> {
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 2 {
            return Err(format!("probe line too short: {line:?}"));
        }
        if let Some(rest) = parts[1].strip_prefix("error:") {
            return Err(format!("probe error for {}: {rest}", parts[0]));
        }
        let fixture = parts[0].to_string();
        match parts[1] {
            "table" if parts.len() >= 6 => {
                let table = parts[2].to_string();
                let table_type = parts[3].to_string();
                let storage = parts[4].to_string();
                let mut records_hex: Vec<String> = if parts[5].is_empty() {
                    Vec::new()
                } else {
                    parts[5].split(',').map(|s| s.trim().to_string()).collect()
                };
                records_hex.sort();
                out.push(MnesiaOracleEntry::Table {
                    fixture,
                    table,
                    table_type,
                    storage,
                    records_hex,
                });
            }
            "dir" if parts.len() >= 4 => {
                let table_count: u32 = parts[2]
                    .parse()
                    .map_err(|e| format!("table_count parse for {fixture}: {e}"))?;
                let mut files: Vec<String> = if parts[3].is_empty() {
                    Vec::new()
                } else {
                    parts[3].split(',').map(|s| s.trim().to_string()).collect()
                };
                files.sort();
                out.push(MnesiaOracleEntry::Dir {
                    fixture,
                    table_count,
                    files,
                });
            }
            kind => {
                return Err(format!(
                    "unrecognised mnesia probe line kind {kind:?}: {line:?}"
                ));
            }
        }
    }
    Ok(out)
}

// ===========================================================================
// TTB fixtures + oracle (rizer-ttb differential oracle)
// ===========================================================================

const TTB_FIXTURE_DIR_REL: &str = "crates/rizer-ttb/tests/fixtures";
const TTB_PROBE_REL: &str = "oracles/ttb/probe.erl";
const TTB_ORACLE_REL: &str = "../rizer-ttb/tests/fixtures/ttb_oracle.toml";

const TTB_FIXTURE_NAMES: &[&str] = &["single-node-typical"];

/// Erlang escript that drives ttb to produce a session directory
/// at the given destination path.
const TTB_GEN_ERL: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Scenario, DestDir]) ->
    run(list_to_atom(Scenario), DestDir),
    ok.

run(single_node_typical, DestDir) ->
    %% TTB writes the session in cwd; cd into a temp staging dir,
    %% then move the produced session-dir contents into DestDir.
    Stage = filename:join(DestDir, "_stage"),
    ok = filelib:ensure_dir(filename:join(Stage, "x")),
    {ok, Cwd0} = file:get_cwd(),
    ok = file:set_cwd(Stage),
    {ok, _} = ttb:tracer(node(), [{file, "session"}]),
    {ok, _} = ttb:p(self(), [c, m, sos, sol, timestamp]),
    %% Generate a few traceable events.
    spawn(fun() ->
        lists:seq(1, 5),
        receive after 30 -> ok end
    end),
    timer:sleep(80),
    stopped = ttb:stop([]),
    {ok, Files} = file:list_dir("."),
    [SessionDir] = [F || F <- Files, lists:prefix("ttb_upload_", F)],
    SessionPath = filename:join(Stage, SessionDir),
    {ok, Inside} = file:list_dir(SessionPath),
    %% Move every file in the session dir up to DestDir.
    lists:foreach(
        fun(Name) ->
            Src = filename:join(SessionPath, Name),
            Dst = filename:join(DestDir, Name),
            {ok, _} = file:copy(Src, Dst)
        end, Inside),
    %% Also copy ttb_last_config since it sits at the cwd level
    %% (mnesia's parallel: a fixture-internal helper file).
    file:set_cwd(Cwd0),
    %% Clean up the staging dir.
    os:cmd("rm -rf " ++ Stage).
"#;

pub fn gen_ttb_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(TTB_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let script_path = tmpdir.path().join("gen_ttb_fixtures.erl");
    fs::write(&script_path, TTB_GEN_ERL).map_err(|e| format!("writing fixture gen script: {e}"))?;

    let scenarios: &[(&str, &str)] = &[("single_node_typical", "single-node-typical")];

    for (scenario, dirname) in scenarios {
        let dest = fixtures_dest.join(dirname);
        if dest.exists() {
            fs::remove_dir_all(&dest)
                .map_err(|e| format!("removing prior {}: {e}", dest.display()))?;
        }
        fs::create_dir_all(&dest).map_err(|e| format!("creating {}: {e}", dest.display()))?;
        let dest_str = dest
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 dest path: {dest:?}"))?
            .to_string();
        eprintln!("gen-ttb-fixtures: generating {scenario} -> {dirname} ...");
        let status = Command::new("escript")
            .arg(&script_path)
            .arg(scenario)
            .arg(&dest_str)
            .current_dir(tmpdir.path())
            .status()
            .map_err(|e| format!("spawning escript for {scenario}: {e}"))?;
        if !status.success() {
            return Err(format!(
                "escript exited non-zero for scenario {scenario} (exit {})",
                status.code().unwrap_or(-1)
            ));
        }
    }

    eprintln!(
        "gen-ttb-fixtures: wrote {} directories to {} (OTP {release})",
        scenarios.len(),
        fixtures_dest.display(),
    );
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum TtbOracleEntry {
    #[serde(rename = "session")]
    Session {
        fixture: String,
        node_count: u32,
        event_count: u32,
        events_hex: Vec<String>,
    },
}

pub fn gen_ttb_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();
    let fixtures_dir = workspace_root.join(TTB_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(TTB_PROBE_REL);
    let output = xtask_dir.join(TTB_ORACLE_REL);

    if !probe.exists() {
        return Err(format!("probe not found at {}", probe.display()));
    }

    let release = otp_release()?;
    let fixture_paths: Vec<PathBuf> = TTB_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name))
        .collect();
    for path in &fixture_paths {
        if !path.exists() {
            return Err(format!(
                "ttb fixture {} missing; run `cargo xtask gen-ttb-fixtures` first",
                path.display()
            ));
        }
    }
    let stdin_lines: Vec<String> = fixture_paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {p:?}"))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;
    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<TtbOracleEntry> = fixture_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_ttb_oracle_line(p, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# ttb_oracle.toml -- committed differential oracle for rizer-ttb\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-ttb-fixtures\n\
         #   cargo xtask gen-ttb-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/ttb/probe.erl\n\
         # Fixtures:    crates/rizer-ttb/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   kind = \"session\" -- one per fixture; fields:\n\
         #     fixture, node_count, event_count,\n\
         #     events_hex (term_to_binary per event, hex, sorted).\n\
         #\n\
         # Note: events_hex carries the literal node atom\n\
         # (`rizer_ttb_fixture@<host>`), so regenerating on a\n\
         # different host produces a diff. The committed bytes\n\
         # always validate; the oracle test asserts node count\n\
         # and event count and treats events_hex as forensic-\n\
         # visibility metadata.\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-ttb-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

fn parse_ttb_oracle_line(fixture_path: &Path, line: &str) -> Result<TtbOracleEntry, String> {
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "probe line too short for {}: {line:?}",
            fixture_path.display()
        ));
    }
    if let Some(rest) = parts[1].strip_prefix("error:") {
        return Err(format!(
            "probe error for {}: {rest}",
            fixture_path.display()
        ));
    }
    let fixture = fixture_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();
    if parts[1] != "session" || parts.len() < 5 {
        return Err(format!(
            "unrecognised ttb probe line for {}: {line:?}",
            fixture_path.display()
        ));
    }
    let node_count: u32 = parts[2]
        .parse()
        .map_err(|e| format!("node_count for {fixture}: {e}"))?;
    let event_count: u32 = parts[3]
        .parse()
        .map_err(|e| format!("event_count for {fixture}: {e}"))?;
    let mut events_hex: Vec<String> = if parts[4].is_empty() {
        Vec::new()
    } else {
        parts[4].split(',').map(|s| s.trim().to_string()).collect()
    };
    events_hex.sort();
    Ok(TtbOracleEntry::Session {
        fixture,
        node_count,
        event_count,
        events_hex,
    })
}

// ===========================================================================
// fprof fixtures + oracle (rizer-fprof differential oracle)
// ===========================================================================

const FPROF_FIXTURE_DIR_REL: &str = "crates/rizer-fprof/tests/fixtures";
const FPROF_PROBE_REL: &str = "oracles/fprof/probe.erl";
const FPROF_ORACLE_REL: &str = "../rizer-fprof/tests/fixtures/fprof_oracle.toml";

const FPROF_FIXTURE_NAMES: &[&str] = &["prime-fold-typical"];

/// Erlang escript that drives fprof to produce a trace file at
/// the given destination path.
const FPROF_GEN_ERL: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Scenario, DestFile]) ->
    run(list_to_atom(Scenario), DestFile),
    ok.

run(prime_fold_typical, DestFile) ->
    Stage = filename:dirname(DestFile),
    StagedTrace = filename:join(Stage, "fprof.trace"),
    %% Build the worker module dynamically so the fixture is
    %% reproducible without committing source code separately.
    Forms = worker_forms(),
    {ok, fprof_worker, Bin, _Warnings} = compile:forms(Forms, [return]),
    {module, fprof_worker} = code:load_binary(fprof_worker, "fprof_worker.erl", Bin),
    %% Trace the worker; fprof:apply runs the function under the
    %% tracer and waits for it to finish.
    ok = fprof:trace([start, {file, StagedTrace}, {procs, all}]),
    Result = fprof_worker:run(),
    ok = fprof:trace([stop]),
    %% Sanity: count_if_prime(1..500) yields 95 primes (incl. 2).
    95 = Result,
    %% Move into place under the destination basename.
    case StagedTrace =:= DestFile of
        true  -> ok;
        false -> ok = file:rename(StagedTrace, DestFile)
    end,
    ok.

worker_forms() ->
    %% A small recursive computation: count primes in 1..500.
    %% Hand-written abstract format so the generator does not
    %% depend on a separate source file.
    [
     {attribute, 1, module, fprof_worker},
     {attribute, 1, export, [{run, 0}]},
     %% run/0 -> lists:foldl(fun count_if_prime/2, 0, lists:seq(1, 500)).
     {function, 2, run, 0,
      [{clause, 2, [], [],
        [{call, 2,
          {remote, 2, {atom, 2, lists}, {atom, 2, foldl}},
          [{'fun', 2, {function, count_if_prime, 2}},
           {integer, 2, 0},
           {call, 2,
            {remote, 2, {atom, 2, lists}, {atom, 2, seq}},
            [{integer, 2, 1}, {integer, 2, 500}]}]}]}]},
     %% count_if_prime(X, Acc) -> case is_prime(X) of true -> Acc+1; _ -> Acc end.
     {function, 3, count_if_prime, 2,
      [{clause, 3, [{var, 3, 'X'}, {var, 3, 'Acc'}], [],
        [{'case', 3, {call, 3, {atom, 3, is_prime}, [{var, 3, 'X'}]},
          [{clause, 3, [{atom, 3, true}], [],
            [{op, 3, '+', {var, 3, 'Acc'}, {integer, 3, 1}}]},
           {clause, 3, [{var, 3, '_'}], [],
            [{var, 3, 'Acc'}]}]}]}]},
     %% is_prime(X) when X < 2 -> false;
     %% is_prime(2) -> true;
     %% is_prime(X) -> is_prime(X, 2).
     {function, 4, is_prime, 1,
      [{clause, 4, [{var, 4, 'X'}],
        [[{op, 4, '<', {var, 4, 'X'}, {integer, 4, 2}}]],
        [{atom, 4, false}]},
       {clause, 4, [{integer, 4, 2}], [],
        [{atom, 4, true}]},
       {clause, 4, [{var, 4, 'X'}], [],
        [{call, 4, {atom, 4, is_prime},
          [{var, 4, 'X'}, {integer, 4, 2}]}]}]},
     %% is_prime(X, D) when D*D > X -> true;
     %% is_prime(X, D) when X rem D =:= 0 -> false;
     %% is_prime(X, D) -> is_prime(X, D + 1).
     {function, 5, is_prime, 2,
      [{clause, 5, [{var, 5, 'X'}, {var, 5, 'D'}],
        [[{op, 5, '>',
           {op, 5, '*', {var, 5, 'D'}, {var, 5, 'D'}},
           {var, 5, 'X'}}]],
        [{atom, 5, true}]},
       {clause, 5, [{var, 5, 'X'}, {var, 5, 'D'}],
        [[{op, 5, '=:=',
           {op, 5, 'rem', {var, 5, 'X'}, {var, 5, 'D'}},
           {integer, 5, 0}}]],
        [{atom, 5, false}]},
       {clause, 5, [{var, 5, 'X'}, {var, 5, 'D'}], [],
        [{call, 5, {atom, 5, is_prime},
          [{var, 5, 'X'},
           {op, 5, '+', {var, 5, 'D'}, {integer, 5, 1}}]}]}]},
     {eof, 6}
    ].
"#;

pub fn gen_fprof_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(FPROF_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let script_path = tmpdir.path().join("gen_fprof_fixtures.erl");
    fs::write(&script_path, FPROF_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    let scenarios: &[(&str, &str)] = &[("prime_fold_typical", "prime-fold-typical")];

    for (scenario, dirname) in scenarios {
        let dest_dir = fixtures_dest.join(dirname);
        if dest_dir.exists() {
            fs::remove_dir_all(&dest_dir)
                .map_err(|e| format!("removing prior {}: {e}", dest_dir.display()))?;
        }
        fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("creating {}: {e}", dest_dir.display()))?;
        let dest_file = dest_dir.join("fprof.trace");
        let dest_str = dest_file
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 dest path: {dest_file:?}"))?
            .to_string();
        eprintln!("gen-fprof-fixtures: generating {scenario} -> {dirname} ...");
        let status = Command::new("escript")
            .arg(&script_path)
            .arg(scenario)
            .arg(&dest_str)
            .current_dir(tmpdir.path())
            .status()
            .map_err(|e| format!("spawning escript for {scenario}: {e}"))?;
        if !status.success() {
            return Err(format!(
                "escript exited non-zero for scenario {scenario} (exit {})",
                status.code().unwrap_or(-1)
            ));
        }
    }

    eprintln!(
        "gen-fprof-fixtures: wrote {} fixtures to {} (OTP {release})",
        scenarios.len(),
        fixtures_dest.display(),
    );
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum FprofOracleEntry {
    #[serde(rename = "profile")]
    Profile {
        fixture: String,
        event_count: u32,
        tag_counts: Vec<(String, u32)>,
        top_mfa_calls: Vec<(String, u32)>,
    },
}

pub fn gen_fprof_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();
    let fixtures_dir = workspace_root.join(FPROF_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(FPROF_PROBE_REL);
    let output = xtask_dir.join(FPROF_ORACLE_REL);

    if !probe.exists() {
        return Err(format!("probe not found at {}", probe.display()));
    }

    let release = otp_release()?;
    let fixture_paths: Vec<PathBuf> = FPROF_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name).join("fprof.trace"))
        .collect();
    for path in &fixture_paths {
        if !path.exists() {
            return Err(format!(
                "fprof fixture {} missing; run `cargo xtask gen-fprof-fixtures` first",
                path.display()
            ));
        }
    }
    let stdin_lines: Vec<String> = fixture_paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {p:?}"))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;
    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<FprofOracleEntry> = fixture_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_fprof_oracle_line(p, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# fprof_oracle.toml -- committed differential oracle for rizer-fprof\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-fprof-fixtures\n\
         #   cargo xtask gen-fprof-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/fprof/probe.erl\n\
         # Fixtures:    crates/rizer-fprof/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   kind = \"profile\" -- one per fixture; fields:\n\
         #     fixture, event_count,\n\
         #     tag_counts: list of (tag-name, count) sorted by tag,\n\
         #     top_mfa_calls: top 20 MFAs by call count, sorted lex.\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-fprof-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

fn parse_fprof_oracle_line(fixture_path: &Path, line: &str) -> Result<FprofOracleEntry, String> {
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "probe line too short for {}: {line:?}",
            fixture_path.display()
        ));
    }
    if let Some(rest) = parts[1].strip_prefix("error:") {
        return Err(format!(
            "probe error for {}: {rest}",
            fixture_path.display()
        ));
    }
    // Fixture name is the parent directory's basename, since each
    // fixture lives at <fixture-name>/fprof.trace.
    let fixture = fixture_path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();
    if parts[1] != "profile" || parts.len() < 5 {
        return Err(format!(
            "unrecognised fprof probe line for {}: {line:?}",
            fixture_path.display()
        ));
    }
    let event_count: u32 = parts[2]
        .parse()
        .map_err(|e| format!("event_count for {fixture}: {e}"))?;
    let tag_counts =
        parse_kv_list(parts[3]).map_err(|e| format!("tag_counts for {fixture}: {e}"))?;
    let top_mfa_calls =
        parse_kv_list(parts[4]).map_err(|e| format!("top_mfa_calls for {fixture}: {e}"))?;
    Ok(FprofOracleEntry::Profile {
        fixture,
        event_count,
        tag_counts,
        top_mfa_calls,
    })
}

/// Parse "key1=N1,key2=N2,..." into a Vec<(String, u32)> in
/// the order the probe emitted them (which is already sorted).
fn parse_kv_list(s: &str) -> Result<Vec<(String, u32)>, String> {
    if s.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in s.split(',') {
        let (k, v) = entry
            .split_once('=')
            .ok_or_else(|| format!("entry missing `=`: {entry:?}"))?;
        let n: u32 = v
            .parse()
            .map_err(|e| format!("non-integer count for {k:?}: {e}"))?;
        out.push((k.to_string(), n));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// gen-project-probe-oracle
// ---------------------------------------------------------------------------

/// Regenerate the rizer-project-probe differential oracle.
///
/// Runs `mix deps.tree --format=plain`, `rebar3 tree`, `gleam deps tree`, and
/// `gleam deps list` against the fixture projects in
/// `crates/rizer-project-probe/tests/fixtures/projects/` and writes verbatim
/// stdout to the corresponding oracle files under
/// `crates/rizer-project-probe/tests/fixtures/oracle/`.
///
/// Requires mix, rebar3, and gleam on PATH (pinned via `mise.toml`).
pub fn gen_project_probe_oracle() -> Result<(), String> {
    let xtask = xtask_dir();
    let workspace_root = xtask
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();
    let probe_dir = workspace_root.join("crates").join("rizer-project-probe");
    let fixtures_dir = probe_dir.join("tests").join("fixtures");
    let projects_dir = fixtures_dir.join("projects");
    let oracle_dir = fixtures_dir.join("oracle");

    std::fs::create_dir_all(&oracle_dir)
        .map_err(|e| format!("could not create oracle dir: {e}"))?;

    // Capture tool versions for provenance. Each tool prints version on its
    // first line; we trim and embed it so a reviewer reading an oracle file
    // can see exactly which tool produced the body.
    let mix_version = run_command(Command::new("mix").arg("--version"), "mix")
        .map(|s| s.lines().last().unwrap_or("unknown").trim().to_string())
        .unwrap_or_else(|_| "unknown".into());
    let rebar3_version = run_command(Command::new("rebar3").arg("--version"), "rebar3")
        .map(|s| s.lines().next().unwrap_or("unknown").trim().to_string())
        .unwrap_or_else(|_| "unknown".into());
    let gleam_version = run_command(Command::new("gleam").arg("--version"), "gleam")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".into());

    // --- mix deps.tree ---
    {
        let mix_root = projects_dir.join("mix_demo");
        eprintln!(
            "gen-project-probe-oracle: running mix deps.tree in {}",
            mix_root.display()
        );
        let out = std::process::Command::new("mix")
            .args(["deps.tree", "--format=plain"])
            .current_dir(&mix_root)
            .output()
            .map_err(|e| format!("failed to spawn mix: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!("mix deps.tree failed: {stderr}"));
        }
        let body = String::from_utf8_lossy(&out.stdout);
        let header = format!(
            "# rizer-project-probe oracle: mix::deps.tree\n\
# Tool: {mix_version}\n\
# Captured against fixtures/projects/mix_demo/\n\
# Regenerate via: cargo xtask gen-project-probe-oracle\n\
#\n\
# Body below is verbatim stdout (--format=plain).\n"
        );
        let contents = format!("{header}{body}");
        std::fs::write(oracle_dir.join("mix_demo.deps_tree.txt"), contents)
            .map_err(|e| format!("could not write mix oracle: {e}"))?;
        eprintln!("gen-project-probe-oracle: wrote mix_demo.deps_tree.txt");
    }

    // --- rebar3 tree ---
    {
        let rebar3_root = projects_dir.join("rebar3_demo");
        eprintln!(
            "gen-project-probe-oracle: running rebar3 tree in {}",
            rebar3_root.display()
        );
        let out = std::process::Command::new("rebar3")
            .arg("tree")
            .current_dir(&rebar3_root)
            .output()
            .map_err(|e| format!("failed to spawn rebar3: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!("rebar3 tree failed: {stderr}"));
        }
        let body = String::from_utf8_lossy(&out.stdout);
        let header = format!(
            "# rizer-project-probe oracle: rebar3::tree\n\
# Tool: {rebar3_version}\n\
# Captured against fixtures/projects/rebar3_demo/\n\
# Regenerate via: cargo xtask gen-project-probe-oracle\n\
#\n\
# Body below is verbatim stdout (ANSI codes and \\x{{NNNN}} Latin-1\n\
# escapes preserved; the parser handles both).\n"
        );
        let contents = format!("{header}{body}");
        std::fs::write(oracle_dir.join("rebar3_demo.tree.txt"), contents)
            .map_err(|e| format!("could not write rebar3 oracle: {e}"))?;
        eprintln!("gen-project-probe-oracle: wrote rebar3_demo.tree.txt");
    }

    // --- gleam deps tree ---
    {
        let gleam_root = projects_dir.join("gleam_demo");
        eprintln!(
            "gen-project-probe-oracle: running gleam deps tree in {}",
            gleam_root.display()
        );
        let out = std::process::Command::new("gleam")
            .args(["deps", "tree"])
            .current_dir(&gleam_root)
            .output()
            .map_err(|e| format!("failed to spawn gleam (deps tree): {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!("gleam deps tree failed: {stderr}"));
        }
        let body = String::from_utf8_lossy(&out.stdout);
        let header = format!(
            "# rizer-project-probe oracle: gleam::deps tree\n\
# Tool: {gleam_version}\n\
# Captured against fixtures/projects/gleam_demo/\n\
# Regenerate via: cargo xtask gen-project-probe-oracle\n\
#\n\
# Body below is verbatim stdout (real UTF-8 box-drawing characters).\n"
        );
        let contents = format!("{header}{body}");
        std::fs::write(oracle_dir.join("gleam_demo.deps_tree.txt"), contents)
            .map_err(|e| format!("could not write gleam tree oracle: {e}"))?;
        eprintln!("gen-project-probe-oracle: wrote gleam_demo.deps_tree.txt");
    }

    // --- gleam deps list ---
    {
        let gleam_root = projects_dir.join("gleam_demo");
        eprintln!(
            "gen-project-probe-oracle: running gleam deps list in {}",
            gleam_root.display()
        );
        let out = std::process::Command::new("gleam")
            .args(["deps", "list"])
            .current_dir(&gleam_root)
            .output()
            .map_err(|e| format!("failed to spawn gleam (deps list): {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!("gleam deps list failed: {stderr}"));
        }
        let body = String::from_utf8_lossy(&out.stdout);
        let header = format!(
            "# rizer-project-probe oracle: gleam::deps list\n\
# Tool: {gleam_version}\n\
# Captured against fixtures/projects/gleam_demo/\n\
# Regenerate via: cargo xtask gen-project-probe-oracle\n\
#\n\
# Body below is verbatim stdout.\n"
        );
        let contents = format!("{header}{body}");
        std::fs::write(oracle_dir.join("gleam_demo.deps_list.txt"), contents)
            .map_err(|e| format!("could not write gleam list oracle: {e}"))?;
        eprintln!("gen-project-probe-oracle: wrote gleam_demo.deps_list.txt");
    }

    eprintln!("gen-project-probe-oracle: done");
    Ok(())
}

// ===========================================================================
// xref fixtures + oracle (rizer-xref)
// ===========================================================================
//
// gen-xref-fixtures  -- erlc-compiles three demo modules to .beam files.
// gen-xref-oracle    -- runs OTP xref:m/1 via an escript, emits xref_oracle.toml.

const XREF_FIXTURE_DIR_REL: &str = "crates/rizer-xref/tests/fixtures";
const XREF_ORACLE_REL: &str = "crates/rizer-xref/tests/fixtures/xref_oracle.toml";

/// Erlang escript that compiles the demo modules to .beam files.
///
/// Arguments: DestDir
/// It writes xref_demo_main.beam, xref_demo_util.beam, xref_demo_dep.beam
/// into DestDir.
const XREF_FIXTURE_GEN_ERL: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([DestDir]) ->
    Sources = [
        {"xref_demo_main.erl",    demo_main_src()},
        {"xref_demo_util.erl",    demo_util_src()},
        {"xref_demo_dep.erl",     demo_dep_src()}
    ],
    lists:foreach(fun({Name, Src}) ->
        SrcPath = filename:join(DestDir, Name),
        ok = file:write_file(SrcPath, Src),
        case compile:file(SrcPath, [debug_info, {outdir, DestDir}]) of
            {ok, _Mod} ->
                io:format("compiled ~s~n", [Name]);
            error ->
                io:format(standard_error, "compile failed: ~s~n", [Name]),
                halt(1);
            {error, Errors, _Warnings} ->
                io:format(standard_error, "compile errors ~s: ~p~n", [Name, Errors]),
                halt(1)
        end
    end, Sources).

demo_main_src() ->
    "-module(xref_demo_main).\n"
    "-export([start/0, helper/1, unused_export/0]).\n"
    "\n"
    "start() ->\n"
    "    R = xref_demo_util:double(21),\n"
    "    xref_demo_dep:run(),\n"
    "    xref_demo_dep:legacy(),\n"
    "    L = lists:reverse([1,2,3]),\n"
    "    A = erlang:atom_to_list(foo),\n"
    "    {R, L, A}.\n"
    "\n"
    "helper(X) ->\n"
    "    xref_demo_main:does_not_exist(X, bar).\n"
    "\n"
    "unused_export() ->\n"
    "    ok.\n".

demo_util_src() ->
    "-module(xref_demo_util).\n"
    "-export([double/1, triple/1, quadruple/1]).\n"
    "\n"
    "double(X)    -> X * 2.\n"
    "triple(X)    -> X * 3.\n"
    "quadruple(X) -> X * 4.\n".

demo_dep_src() ->
    "-module(xref_demo_dep).\n"
    "-export([run/0, legacy/0]).\n"
    "-deprecated([{legacy, 0}]).\n"
    "\n"
    "run()    -> ok.\n"
    "legacy() -> ok.\n".
"#;

/// Erlang escript that loads all three fixture .beam files into one xref
/// session and runs the analysis queries that correspond to what our
/// Rust analyze() function computes. Emits one tab-separated line per module:
///   module\tdeprecated_mfas\tundefined_mfas\tunused_export_mfas
///
/// Each mfa list is semicolon-separated, each mfa is "M:F/A".
///
/// Note: we add the three analysed modules into xref and treat no code path
/// as the "library" (so calls to lists:reverse etc. appear as undefined in
/// the oracle). The Rust test supplies a LibraryModule for lists/1 which
/// filters those out. The oracle therefore records the raw xref output; the
/// Rust test only asserts that oracle undefined entries appear in our output
/// (subset check), not exact equality, which accommodates the library filter.
const XREF_ORACLE_ERL: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([FixtureDir]) ->
    Modules = ["xref_demo_main", "xref_demo_util", "xref_demo_dep"],
    BeamPaths = [filename:join(FixtureDir, M ++ ".beam") || M <- Modules],

    {ok, XS} = xref:start([]),
    try
        xref:set_default(XS, [{warnings, false}]),
        lists:foreach(fun(P) ->
            {ok, _} = xref:add_module(XS, P, [{warnings, false}])
        end, BeamPaths),

        %% Collect per-analysis results for the whole set.
        {ok, UndefinedRaw}    = xref:analyze(XS, undefined_functions),
        {ok, UnusedExports}   = xref:analyze(XS, exports_not_used),
        {ok, DeprecatedRaw}   = xref:analyze(XS, deprecated_functions),

        lists:foreach(fun(ModName) ->
            ModAtom = list_to_atom(ModName),
            Undefined  = [MFA || {M,_,_} = MFA <- UndefinedRaw,  M =:= ModAtom],
            Unused     = [MFA || {M,_,_} = MFA <- UnusedExports,  M =:= ModAtom],
            Deprecated = [MFA || {M,_,_} = MFA <- DeprecatedRaw, M =:= ModAtom],
            io:format("~s\t~s\t~s\t~s~n", [
                ModName,
                encode_mfa_list(Deprecated),
                encode_mfa_list(Undefined),
                encode_mfa_list(Unused)
            ])
        end, Modules)
    after
        xref:stop(XS)
    end.

encode_mfa_list([]) -> "";
encode_mfa_list(MFAs) ->
    Parts = lists:map(fun({M, F, A}) ->
        lists:flatten(io_lib:format("~w:~w/~w", [M, F, A]))
    end, MFAs),
    string:join(Parts, ";").
"#;

/// Compile the three xref demo modules to .beam files.
pub fn gen_xref_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or("could not determine workspace root from xtask CARGO_MANIFEST_DIR")?
        .to_path_buf();

    let fixtures_dir = workspace_root.join(XREF_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dir)
        .map_err(|e| format!("creating {}: {e}", fixtures_dir.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;

    let script_path = tmpdir.path().join("gen_xref_fixtures.erl");
    fs::write(&script_path, XREF_FIXTURE_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    let fixtures_str = fixtures_dir
        .to_str()
        .ok_or("non-UTF-8 fixtures path")?
        .to_string();

    eprintln!(
        "gen-xref-fixtures: compiling demo modules to {} ...",
        fixtures_dir.display()
    );

    let status = Command::new("escript")
        .arg(&script_path)
        .arg(&fixtures_str)
        .current_dir(tmpdir.path())
        .status()
        .map_err(|e| format!("spawning escript: {e}"))?;

    if !status.success() {
        return Err(format!(
            "escript exited non-zero (exit {})",
            status.code().unwrap_or(-1)
        ));
    }

    let beams = [
        "xref_demo_main.beam",
        "xref_demo_util.beam",
        "xref_demo_dep.beam",
    ];
    for b in &beams {
        let path = fixtures_dir.join(b);
        if !path.exists() {
            return Err(format!("expected fixture not produced: {}", path.display()));
        }
        eprintln!("  wrote {}", path.display());
    }

    eprintln!("gen-xref-fixtures: done (OTP {release})");
    Ok(())
}

/// Regenerate the rizer-xref differential oracle.
///
/// Runs OTP `xref:m/1` via an escript against each fixture .beam and
/// writes `xref_oracle.toml`.
///
/// Oracle TOML schema:
///   [[entry]]
///   module        -- module name (string)
///   deprecated    -- [["M", "F", A], ...]  (xmfa triples)
///   undefined     -- [["M", "F", A], ...]
///   unused_exports -- [["M", "F", A], ...]
pub fn gen_xref_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or("could not determine workspace root from xtask CARGO_MANIFEST_DIR")?
        .to_path_buf();

    let fixtures_dir = workspace_root.join(XREF_FIXTURE_DIR_REL);
    let oracle_path = workspace_root.join(XREF_ORACLE_REL);

    let modules = ["xref_demo_main", "xref_demo_util", "xref_demo_dep"];

    for m in &modules {
        let beam = fixtures_dir.join(format!("{m}.beam"));
        if !beam.exists() {
            return Err(format!(
                "fixture {} missing; run `cargo xtask gen-xref-fixtures` first",
                beam.display()
            ));
        }
    }

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;

    let script_path = tmpdir.path().join("gen_xref_oracle.erl");
    fs::write(&script_path, XREF_ORACLE_ERL)
        .map_err(|e| format!("writing oracle gen script: {e}"))?;

    let fixtures_str = fixtures_dir
        .to_str()
        .ok_or("non-UTF-8 fixtures path")?
        .to_string();

    let out = Command::new("escript")
        .arg(&script_path)
        .arg(&fixtures_str)
        .current_dir(tmpdir.path())
        .output()
        .map_err(|e| format!("spawning escript: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("oracle escript exited non-zero: {}", stderr.trim()));
    }

    let stdout =
        String::from_utf8(out.stdout).map_err(|e| format!("oracle output not UTF-8: {e}"))?;

    let mut entries: Vec<XrefOracleEntry> = Vec::new();

    for line in stdout.lines().filter(|l| !l.is_empty()) {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() != 4 {
            return Err(format!(
                "oracle output line has {} fields, expected 4: {line:?}",
                parts.len()
            ));
        }
        let module = parts[0].to_string();
        let deprecated = parse_mfa_list(parts[1])?;
        let undefined = parse_mfa_list(parts[2])?;
        let unused_exports = parse_mfa_list(parts[3])?;
        entries.push(XrefOracleEntry {
            module,
            deprecated,
            undefined,
            unused_exports,
        });
    }

    if entries.len() != modules.len() {
        return Err(format!(
            "expected {} oracle entries, got {} -- stdout: {}",
            modules.len(),
            entries.len(),
            stdout.trim()
        ));
    }

    let header = format!(
        "# xref_oracle.toml -- committed differential oracle for rizer-xref\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-xref-fixtures\n\
         #   cargo xtask gen-xref-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Fixtures:    crates/rizer-xref/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   module        -- module name\n\
         #   deprecated    -- [[M, F, A], ...] xmfa triples deprecated and called\n\
         #   undefined     -- [[M, F, A], ...] xmfa triples that are undefined\n\
         #   unused_exports -- [[M, F, A], ...] exports not used by any analysed module\n",
    );

    let count = entries.len();
    let body = toml::to_string(&XrefOracleFile { entry: entries })
        .map_err(|e| format!("serialising oracle TOML: {e}"))?;
    write_oracle_file(&oracle_path, &header, &body)?;

    eprintln!(
        "gen-xref-oracle: wrote {count} oracle entries to {} (OTP {release})",
        oracle_path.display()
    );
    Ok(())
}

#[derive(Serialize)]
struct XrefOracleFile {
    entry: Vec<XrefOracleEntry>,
}

#[derive(Serialize)]
struct XrefOracleEntry {
    /// Module name.
    module: String,
    /// [M, F, A] triples that are deprecated and called.
    deprecated: Vec<Vec<String>>,
    /// [M, F, A] triples that are undefined (not in analysed set, library, or BIFs).
    undefined: Vec<Vec<String>>,
    /// [M, F, A] triples that are exported but not imported by any analysed module.
    unused_exports: Vec<Vec<String>>,
}

/// Parse a semicolon-separated list of "M:F/A" strings into [[M, F, A]] triples.
/// Empty string returns empty vec.
fn parse_mfa_list(s: &str) -> Result<Vec<Vec<String>>, String> {
    if s.is_empty() {
        return Ok(Vec::new());
    }
    s.split(';')
        .map(|mfa| {
            // Format: "M:F/A"
            let colon = mfa
                .rfind(':')
                .ok_or_else(|| format!("no ':' in mfa {mfa:?}"))?;
            let slash = mfa
                .rfind('/')
                .ok_or_else(|| format!("no '/' in mfa {mfa:?}"))?;
            if slash <= colon {
                return Err(format!("bad mfa format {mfa:?}"));
            }
            let m = mfa[..colon].to_string();
            let f = mfa[colon + 1..slash].to_string();
            let a = mfa[slash + 1..].to_string();
            Ok(vec![m, f, a])
        })
        .collect()
}

// ===========================================================================
// gen-eprof-fixtures / gen-eprof-oracle
// ===========================================================================

const EPROF_FIXTURE_DIR_REL: &str = "crates/rizer-eprof/tests/fixtures";
const EPROF_PROBE_REL: &str = "oracles/eprof/probe.erl";
const EPROF_ORACLE_REL: &str = "../rizer-eprof/tests/fixtures/eprof_oracle.toml";

const EPROF_FIXTURE_NAMES: &[&str] = &[
    "procs-typical",
    "total-typical",
    "multi-process",
    "empty",
    "filtered-empty",
];

/// Erlang escript that drives eprof to produce a log file and a
/// companion `.oracle.term` file at the given destination directory.
///
/// Invoked as: `escript <script> <scenario> <dest_dir>`
///
/// For each scenario the escript:
///   1. Runs the workload under eprof, writes `<dest_dir>/eprof.log`.
///   2. Extracts the underlying bpd integer state before formatting.
///   3. Writes `<dest_dir>/oracle.term` -- a structured Erlang term
///      holding the data the Rust oracle test will compare against.
///
/// oracle.term shape:
///   {Mode, [{PidString, TotalCalls, TotalUs, TopMfas}]}
///   Mode = procs | total
///   TopMfas = [{MfaString, Calls, Us}]  -- top 20, lex-sorted
const EPROF_GEN_ERL: &str = r#"#!/usr/bin/env escript
%%! -noshell
%%
%% gen_eprof_fixtures.erl -- generate eprof fixture log + oracle.term
%%
%% Invoked as: escript <script> <scenario> <dest_dir>
%%
%% bpd record shape (eprof.erl):
%%   {bpd, N, Us, P, Mfa}
%%   P   = gb_tree: Pid -> [{Mfa, {Count, Us}}]
%%   Mfa = [{Mfa, {Count, Us}}]  (total aggregate list)
%%
%% oracle.term shape:
%%   {Mode, [{PidString, TotalCalls, TotalUs, TopMfas}]}
%%   TopMfas = [{MfaString, Calls, Us}] -- top 20, lex-sorted by MFA string

main([Scenario, DestDir]) ->
    ok = filelib:ensure_dir(DestDir ++ "/"),
    %% Build a stable worker module so MFAs in the eprof output are
    %% reproducible across regenerations. Without this, escript wraps
    %% inline lambdas in a synthetic module whose name embeds timestamps.
    ensure_worker(),
    run(list_to_atom(Scenario), DestDir),
    ok.

ensure_worker() ->
    case code:is_loaded(eprof_worker) of
        false ->
            Forms = worker_forms(),
            {ok, eprof_worker, Bin, _Warnings} = compile:forms(Forms, [return]),
            {module, eprof_worker} = code:load_binary(eprof_worker, "eprof_worker.erl", Bin),
            ok;
        _ -> ok
    end.

worker_forms() ->
    %% sum_to(N) -> lists:foldl(fun eprof_worker:add/2, 0, lists:seq(1, N)).
    %% add(X, A) -> X + A.
    %% Hand-written abstract format so the generator does not depend
    %% on an external source file.
    [
     {attribute, 1, module, eprof_worker},
     {attribute, 1, export, [{sum_to, 1}, {add, 2}]},
     {function, 2, sum_to, 1,
      [{clause, 2, [{var, 2, 'N'}], [],
        [{call, 2,
          {remote, 2, {atom, 2, lists}, {atom, 2, foldl}},
          [{'fun', 2, {function, {atom, 2, eprof_worker},
                                 {atom, 2, add},
                                 {integer, 2, 2}}},
           {integer, 2, 0},
           {call, 2,
            {remote, 2, {atom, 2, lists}, {atom, 2, seq}},
            [{integer, 2, 1}, {var, 2, 'N'}]}]}]}]},
     {function, 3, add, 2,
      [{clause, 3, [{var, 3, 'X'}, {var, 3, 'A'}], [],
        [{op, 3, '+', {var, 3, 'X'}, {var, 3, 'A'}}]}]},
     {eof, 4}
    ].

%% ---- procs_typical: lists:foldl over lists:seq(1,10000), analyze procs ----
run(procs_typical, DestDir) ->
    LogFile = filename:join(DestDir, "eprof.log"),
    eprof:start(),
    eprof:log(LogFile),
    eprof:start_profiling([self()]),
    eprof_worker:sum_to(10000),
    eprof:stop_profiling(),
    eprof:analyze(procs, []),
    Bpd = eprof:dump_data(),
    eprof:stop(),
    write_oracle(DestDir, procs, Bpd);

%% ---- total_typical: same workload, analyze total ----
run(total_typical, DestDir) ->
    LogFile = filename:join(DestDir, "eprof.log"),
    eprof:start(),
    eprof:log(LogFile),
    eprof:start_profiling([self()]),
    eprof_worker:sum_to(10000),
    eprof:stop_profiling(),
    eprof:analyze(total, []),
    Bpd = eprof:dump_data(),
    eprof:stop(),
    write_oracle(DestDir, total, Bpd);

%% ---- multi_process: two child processes each do small work ----
%%
%% Coordination: parent spawns children with start as a sync signal,
%% then calls start_profiling before signalling them to start, and
%% waits for both to finish. This ensures both pids are captured.
%% Children call into the stable eprof_worker module so MFAs in the
%% output are reproducible (no escript-synthetic module names).
run(multi_process, DestDir) ->
    LogFile = filename:join(DestDir, "eprof.log"),
    eprof:start(),
    eprof:log(LogFile),
    Self = self(),
    Child1 = spawn(fun() ->
        receive start -> ok end,
        eprof_worker:sum_to(5000),
        Self ! {done, self()}
    end),
    Child2 = spawn(fun() ->
        receive start -> ok end,
        eprof_worker:sum_to(2500),
        Self ! {done, self()}
    end),
    eprof:start_profiling([Child1, Child2]),
    Child1 ! start,
    Child2 ! start,
    receive {done, Child1} -> ok end,
    receive {done, Child2} -> ok end,
    eprof:stop_profiling(),
    eprof:analyze(procs, []),
    Bpd = eprof:dump_data(),
    eprof:stop(),
    write_oracle(DestDir, procs, Bpd);

%% ---- empty: nothing_to_analyze (no profiling done) ----
run(empty, DestDir) ->
    LogFile = filename:join(DestDir, "eprof.log"),
    eprof:start(),
    eprof:log(LogFile),
    nothing_to_analyze = eprof:analyze(procs, []),
    eprof:stop(),
    %% Empty file: oracle has no processes.
    write_oracle_term(DestDir, {procs, []});

%% ---- filtered_empty: filter removes all rows ----
%%
%% The filter hides ALL data rows from the text output; the bpd still
%% holds the underlying data. The oracle must reflect what the TEXT
%% file contains (zero rows), not the raw bpd. We record the per-
%% process total from the bpd but with an empty MFA list, matching
%% what the Rust parser will see (a block with two adjacent separator
%% lines and no data rows between them).
run(filtered_empty, DestDir) ->
    LogFile = filename:join(DestDir, "eprof.log"),
    eprof:start(),
    eprof:log(LogFile),
    eprof:start_profiling([self()]),
    eprof_worker:sum_to(100),
    eprof:stop_profiling(),
    %% Filter requires calls >= 1000000 -- removes all rows.
    eprof:analyze(procs, [{filter, [{calls, 1000000}]}]),
    {bpd, _N, _Us, P, _MfaList} = eprof:dump_data(),
    eprof:stop(),
    %% Build oracle with empty MFA lists per process (filter removed them all).
    PidList = gb_trees:to_list(P),
    Procs = lists:filtermap(fun({Pid, MfaList}) ->
        Pairs = [{C, U} || {_MFA, {C, U}} <- MfaList, C > 0 orelse U > 0],
        {TotalCalls, TotalUs} = lists:foldl(fun({C, U}, {AC, AU}) ->
            {AC + C, AU + U}
        end, {0, 0}, Pairs),
        case TotalCalls =:= 0 andalso TotalUs =:= 0 of
            true  -> false;
            false ->
                PidStr = pid_to_string(Pid),
                {true, {PidStr, TotalCalls, TotalUs, []}}
        end
    end, PidList),
    write_oracle_term(DestDir, {procs, Procs}).

%% ---------------------------------------------------------------------------
%% Oracle writing
%% ---------------------------------------------------------------------------

write_oracle(DestDir, Mode, Bpd) ->
    Processes = bpd_to_oracle_processes(Mode, Bpd),
    write_oracle_term(DestDir, {Mode, Processes}).

write_oracle_term(DestDir, Term) ->
    OraclePath = filename:join(DestDir, "oracle.term"),
    Str = io_lib:format("~w", [Term]),
    ok = file:write_file(OraclePath, unicode:characters_to_binary(Str)).

%% bpd record: {bpd, N, Us, P, Mfa}
%%   P   = gb_tree mapping Pid -> [{Mfa, {Count, Us}}]
%%   Mfa = [{Mfa, {Count, Us}}]  (total aggregate)

bpd_to_oracle_processes(total, {bpd, _N, _Us, _P, MfaList}) ->
    %% Total mode uses the aggregate MFA list directly.
    Pairs = [{mfa_to_string(MFA), C, U}
             || {MFA, {C, U}} <- MfaList, C > 0 orelse U > 0],
    {TotalCalls, TotalUs} = sum_mfas(Pairs),
    TopMfas = top_mfas(Pairs, 20),
    [{"total", TotalCalls, TotalUs, TopMfas}];
bpd_to_oracle_processes(procs, {bpd, _N, _Us, P, _MfaList}) ->
    %% Procs mode: one entry per process in the pid tree.
    PidList = gb_trees:to_list(P),
    lists:filtermap(fun({Pid, MfaList}) ->
        Pairs = [{mfa_to_string(MFA), C, U}
                 || {MFA, {C, U}} <- MfaList, C > 0 orelse U > 0],
        {TotalCalls, TotalUs} = sum_mfas(Pairs),
        case TotalCalls =:= 0 andalso TotalUs =:= 0 of
            true  -> false;
            false ->
                TopMfas = top_mfas(Pairs, 20),
                PidStr = pid_to_string(Pid),
                {true, {PidStr, TotalCalls, TotalUs, TopMfas}}
        end
    end, PidList).

sum_mfas(Pairs) ->
    lists:foldl(fun({_MfaStr, C, U}, {AC, AU}) ->
        {AC + C, AU + U}
    end, {0, 0}, Pairs).

top_mfas(Pairs, N) ->
    %% Sort by (-calls, lex-mfa), take top N, then re-sort lex by MFA string.
    Sorted = lists:sort(fun({K1, V1, _}, {K2, V2, _}) ->
        if V1 > V2 -> true;
           V1 < V2 -> false;
           true -> K1 =< K2
        end
    end, Pairs),
    Top = lists:sublist(Sorted, N),
    lists:sort(fun({K1, _, _}, {K2, _, _}) -> K1 =< K2 end, Top).

mfa_to_string({M, F, A}) ->
    lists:flatten(io_lib:format("~w:~tw/~w", [M, F, A])).

pid_to_string(Pid) ->
    lists:flatten(io_lib:format("~w", [Pid])).
"#;

pub fn gen_eprof_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(EPROF_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let script_path = tmpdir.path().join("gen_eprof_fixtures.erl");
    fs::write(&script_path, EPROF_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    // (scenario atom name, directory name)
    let scenarios: &[(&str, &str)] = &[
        ("procs_typical", "procs-typical"),
        ("total_typical", "total-typical"),
        ("multi_process", "multi-process"),
        ("empty", "empty"),
        ("filtered_empty", "filtered-empty"),
    ];

    for (scenario, dirname) in scenarios {
        let dest_dir = fixtures_dest.join(dirname);
        if dest_dir.exists() {
            fs::remove_dir_all(&dest_dir)
                .map_err(|e| format!("removing prior {}: {e}", dest_dir.display()))?;
        }
        fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("creating {}: {e}", dest_dir.display()))?;
        let dest_str = dest_dir
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 dest path: {dest_dir:?}"))?
            .to_string();
        eprintln!("gen-eprof-fixtures: generating {scenario} -> {dirname} ...");
        let status = Command::new("escript")
            .arg(&script_path)
            .arg(scenario)
            .arg(&dest_str)
            .current_dir(tmpdir.path())
            .status()
            .map_err(|e| format!("spawning escript for {scenario}: {e}"))?;
        if !status.success() {
            return Err(format!(
                "escript exited non-zero for scenario {scenario} (exit {})",
                status.code().unwrap_or(-1)
            ));
        }
    }

    eprintln!(
        "gen-eprof-fixtures: wrote {} fixtures to {} (OTP {release})",
        scenarios.len(),
        fixtures_dest.display(),
    );
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum EprofOracleEntry {
    #[serde(rename = "analysis")]
    Analysis {
        fixture: String,
        mode: String,
        processes: Vec<EprofOracleProcess>,
    },
}

#[derive(Serialize)]
struct EprofOracleProcess {
    pid: String,
    total_calls: u64,
    total_us: u64,
    top_mfa_calls: Vec<(String, u64, u64)>,
}

pub fn gen_eprof_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();
    let fixtures_dir = workspace_root.join(EPROF_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(EPROF_PROBE_REL);
    let output = xtask_dir.join(EPROF_ORACLE_REL);

    if !probe.exists() {
        return Err(format!("probe not found at {}", probe.display()));
    }

    let release = otp_release()?;

    // The probe reads oracle.term paths (one per fixture directory).
    let oracle_paths: Vec<PathBuf> = EPROF_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name).join("oracle.term"))
        .collect();

    for path in &oracle_paths {
        if !path.exists() {
            return Err(format!(
                "eprof oracle.term {} missing; run `cargo xtask gen-eprof-fixtures` first",
                path.display()
            ));
        }
    }

    let stdin_lines: Vec<String> = oracle_paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {p:?}"))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<EprofOracleEntry> = oracle_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_eprof_oracle_line(p, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# eprof_oracle.toml -- committed differential oracle for rizer-eprof\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-eprof-fixtures\n\
         #   cargo xtask gen-eprof-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/eprof/probe.erl\n\
         # Fixtures:    crates/rizer-eprof/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   kind = \"analysis\" -- one per fixture; fields:\n\
         #     fixture, mode (procs|total),\n\
         #     processes: list of {{pid, total_calls, total_us, top_mfa_calls}}\n\
         #       top_mfa_calls: top 20 MFAs by call count, lex-sorted,\n\
         #                      each entry is [mfa_string, calls, time_us]\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-eprof-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

fn parse_eprof_oracle_line(oracle_path: &Path, line: &str) -> Result<EprofOracleEntry, String> {
    let parts: Vec<&str> = line.splitn(4, '\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "probe line too short for {}: {line:?}",
            oracle_path.display()
        ));
    }
    if let Some(rest) = parts[1].strip_prefix("error:") {
        return Err(format!("probe error for {}: {rest}", oracle_path.display()));
    }
    // Fixture name is the parent directory's basename.
    let fixture = oracle_path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    if parts[1] != "analysis" || parts.len() < 4 {
        return Err(format!(
            "unrecognised eprof probe line for {}: {line:?}",
            oracle_path.display()
        ));
    }

    let mode = parts[2].to_string();
    let proc_block = parts[3];

    let processes = parse_eprof_processes(proc_block, &fixture)?;

    Ok(EprofOracleEntry::Analysis {
        fixture,
        mode,
        processes,
    })
}

/// Parse the per-process block from the probe line.
///
/// Format: `pid1|calls1|us1|mfa1=c1:t1,...;pid2|...`
/// Empty string -> no processes (empty/nothing_to_analyze case).
fn parse_eprof_processes(block: &str, fixture: &str) -> Result<Vec<EprofOracleProcess>, String> {
    if block.trim().is_empty() {
        return Ok(Vec::new());
    }
    block
        .split(';')
        .map(|proc_str| parse_eprof_process(proc_str.trim(), fixture))
        .collect()
}

fn parse_eprof_process(s: &str, fixture: &str) -> Result<EprofOracleProcess, String> {
    // Format: `pid|calls|us|mfa1=c1:t1,...`
    let mut parts = s.splitn(4, '|');
    let pid = parts
        .next()
        .ok_or_else(|| format!("process entry missing pid in {fixture}: {s:?}"))?
        .to_string();
    let total_calls: u64 = parts
        .next()
        .ok_or_else(|| format!("process entry missing calls in {fixture}: {s:?}"))?
        .parse()
        .map_err(|e| format!("invalid total_calls in {fixture}: {e}"))?;
    let total_us: u64 = parts
        .next()
        .ok_or_else(|| format!("process entry missing us in {fixture}: {s:?}"))?
        .parse()
        .map_err(|e| format!("invalid total_us in {fixture}: {e}"))?;
    let mfa_str = parts.next().unwrap_or("");
    let top_mfa_calls = parse_eprof_mfas(mfa_str, fixture)?;

    Ok(EprofOracleProcess {
        pid,
        total_calls,
        total_us,
        top_mfa_calls,
    })
}

/// Parse `mfa1=c1:t1,mfa2=c2:t2,...` into `Vec<(String, u64, u64)>`.
fn parse_eprof_mfas(s: &str, fixture: &str) -> Result<Vec<(String, u64, u64)>, String> {
    if s.is_empty() {
        return Ok(Vec::new());
    }
    s.split(',')
        .map(|entry| {
            // Split on '=' to get mfa_string and counts.
            // The mfa string itself can contain '=' in theory? No -- atom chars
            // don't include '='. Safe to split on first '='.
            let eq_pos = entry
                .find('=')
                .ok_or_else(|| format!("mfa entry missing '=' in {fixture}: {entry:?}"))?;
            let mfa = entry[..eq_pos].to_string();
            let counts = &entry[eq_pos + 1..];
            // counts: "calls:us"
            let colon_pos = counts
                .find(':')
                .ok_or_else(|| format!("mfa counts missing ':' in {fixture}: {counts:?}"))?;
            let calls: u64 = counts[..colon_pos]
                .parse()
                .map_err(|e| format!("invalid calls in {fixture}: {e}"))?;
            let us: u64 = counts[colon_pos + 1..]
                .parse()
                .map_err(|e| format!("invalid us in {fixture}: {e}"))?;
            Ok((mfa, calls, us))
        })
        .collect()
}

// ===========================================================================
// gen-cprof-fixtures / gen-cprof-oracle
// ===========================================================================

const CPROF_FIXTURE_DIR_REL: &str = "crates/rizer-cprof/tests/fixtures";
const CPROF_PROBE_REL: &str = "oracles/cprof/probe.erl";
const CPROF_ORACLE_REL: &str = "../rizer-cprof/tests/fixtures/cprof_oracle.toml";

const CPROF_FIXTURE_NAMES: &[&str] = &["typical-analyse-1", "single-module", "empty"];

/// Erlang escript that drives cprof to produce ETF fixture files.
///
/// Invoked as: `escript <script> <scenario> <dest_dir>`
///
/// For each scenario the escript:
///   1. Runs the workload under cprof.
///   2. Calls `cprof:analyse(0)` (Limit=0 keeps all functions).
///   3. Writes `term_to_binary(Result)` to `<dest_dir>/cprof.etf`.
///
/// The probe (`probe.erl`) later decodes those bytes via `binary_to_term/1`
/// to produce the oracle TOML. No separate `oracle.term` is needed:
/// the .etf file IS the cprof output term.
const CPROF_GEN_ERL: &str = r#"#!/usr/bin/env escript
%%! -noshell
%%
%% gen_cprof_fixtures.erl -- generate cprof fixture ETF files
%%
%% Invoked as: escript <script> <scenario> <dest_dir>
%%
%% Writes term_to_binary(cprof:analyse(0)) to <dest_dir>/cprof.etf.

main([Scenario, DestDir]) ->
    ok = filelib:ensure_dir(DestDir ++ "/"),
    %% Build a stable worker module so MFA strings are reproducible
    %% across regenerations. compile:forms gives us a module without
    %% escript-synthetic name noise.
    ensure_worker(),
    run(list_to_atom(Scenario), DestDir),
    ok.

ensure_worker() ->
    case code:is_loaded(cprof_worker) of
        false ->
            Forms = worker_forms(),
            {ok, cprof_worker, Bin, _Warnings} = compile:forms(Forms, [return]),
            {module, cprof_worker} = code:load_binary(cprof_worker, "cprof_worker.erl", Bin),
            ok;
        _ -> ok
    end.

worker_forms() ->
    %% sum_to(N) -> lists:foldl(fun cprof_worker:add/2, 0, lists:seq(1, N)).
    %% add(X, A) -> X + A.
    %% Hand-written abstract format so the generator does not depend
    %% on an external source file.
    [
     {attribute, 1, module, cprof_worker},
     {attribute, 1, export, [{sum_to, 1}, {add, 2}]},
     {function, 2, sum_to, 1,
      [{clause, 2, [{var, 2, 'N'}], [],
        [{call, 2,
          {remote, 2, {atom, 2, lists}, {atom, 2, foldl}},
          [{'fun', 2, {function, {atom, 2, cprof_worker},
                                 {atom, 2, add},
                                 {integer, 2, 2}}},
           {integer, 2, 0},
           {call, 2,
            {remote, 2, {atom, 2, lists}, {atom, 2, seq}},
            [{integer, 2, 1}, {var, 2, 'N'}]}]}]}]},
     {function, 3, add, 2,
      [{clause, 3, [{var, 3, 'X'}, {var, 3, 'A'}], [],
        [{op, 3, '+', {var, 3, 'X'}, {var, 3, 'A'}}]}]},
     {eof, 4}
    ].

%% ---- typical-analyse-1: sum_to(10000), analyse(0), 2-tuple form ----
run('typical-analyse-1', DestDir) ->
    cprof:start({cprof_worker, '_', '_'}),
    cprof_worker:sum_to(10000),
    cprof:pause(),
    Result = cprof:analyse(0),
    cprof:stop(),
    write_etf(DestDir, Result);

%% ---- single-module: same workload, analyse(cprof_worker, 0), 3-tuple form ----
run('single-module', DestDir) ->
    cprof:start({cprof_worker, '_', '_'}),
    cprof_worker:sum_to(10000),
    cprof:pause(),
    Result = cprof:analyse(cprof_worker, 0),
    cprof:stop(),
    write_etf(DestDir, Result);

%% ---- empty: start with non-matching pattern, analyse(0) -> {0, []} ----
%%
%% cprof:start/3 with a non-matching pattern sets zero breakpoints.
%% analyse(0) over all loaded modules finds nothing traced -> {0, []}.
run(empty, DestDir) ->
    cprof:start({nonexistent_module_xyz_rizer, '_', '_'}),
    cprof:pause(),
    Result = cprof:analyse(0),
    cprof:stop(),
    write_etf(DestDir, Result).

write_etf(DestDir, Term) ->
    Path = filename:join(DestDir, "cprof.etf"),
    Bin = term_to_binary(Term),
    ok = file:write_file(Path, Bin).
"#;

pub fn gen_cprof_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(CPROF_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let script_path = tmpdir.path().join("gen_cprof_fixtures.erl");
    fs::write(&script_path, CPROF_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    // (scenario atom name, directory name)
    let scenarios: &[(&str, &str)] = &[
        ("typical-analyse-1", "typical-analyse-1"),
        ("single-module", "single-module"),
        ("empty", "empty"),
    ];

    for (scenario, dirname) in scenarios {
        let dest_dir = fixtures_dest.join(dirname);
        if dest_dir.exists() {
            fs::remove_dir_all(&dest_dir)
                .map_err(|e| format!("removing prior {}: {e}", dest_dir.display()))?;
        }
        fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("creating {}: {e}", dest_dir.display()))?;
        let dest_str = dest_dir
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 dest path: {dest_dir:?}"))?
            .to_string();
        eprintln!("gen-cprof-fixtures: generating {scenario} -> {dirname} ...");
        let status = Command::new("escript")
            .arg(&script_path)
            .arg(scenario)
            .arg(&dest_str)
            .current_dir(tmpdir.path())
            .status()
            .map_err(|e| format!("spawning escript for {scenario}: {e}"))?;
        if !status.success() {
            return Err(format!(
                "escript exited non-zero for scenario {scenario} (exit {})",
                status.code().unwrap_or(-1)
            ));
        }
    }

    eprintln!(
        "gen-cprof-fixtures: wrote {} fixtures to {} (OTP {release})",
        scenarios.len(),
        fixtures_dest.display(),
    );
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum CprofOracleEntry {
    #[serde(rename = "analysis")]
    Analysis {
        fixture: String,
        total_call_count: u64,
        modules: Vec<CprofOracleModule>,
    },
}

#[derive(Serialize)]
struct CprofOracleModule {
    module: String,
    mod_call_count: u64,
    top_funcs: Vec<(String, u64)>,
}

pub fn gen_cprof_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();
    let fixtures_dir = workspace_root.join(CPROF_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(CPROF_PROBE_REL);
    let output = xtask_dir.join(CPROF_ORACLE_REL);

    if !probe.exists() {
        return Err(format!("probe not found at {}", probe.display()));
    }

    let release = otp_release()?;

    // The probe reads cprof.etf paths (one per fixture directory).
    let etf_paths: Vec<PathBuf> = CPROF_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name).join("cprof.etf"))
        .collect();

    for path in &etf_paths {
        if !path.exists() {
            return Err(format!(
                "cprof fixture {} missing; run `cargo xtask gen-cprof-fixtures` first",
                path.display()
            ));
        }
    }

    let stdin_lines: Vec<String> = etf_paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {p:?}"))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<CprofOracleEntry> = etf_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_cprof_oracle_line(p, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# cprof_oracle.toml -- committed differential oracle for rizer-cprof\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-cprof-fixtures\n\
         #   cargo xtask gen-cprof-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/cprof/probe.erl\n\
         # Fixtures:    crates/rizer-cprof/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   kind = \"analysis\" -- one per fixture; fields:\n\
         #     fixture, total_call_count,\n\
         #     modules: list of {{module, mod_call_count, top_funcs}}\n\
         #       top_funcs: top 20 functions by call count, lex-sorted,\n\
         #                  each entry is [mfa_string, call_count]\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-cprof-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

fn parse_cprof_oracle_line(etf_path: &Path, line: &str) -> Result<CprofOracleEntry, String> {
    let parts: Vec<&str> = line.splitn(4, '\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "probe line too short for {}: {line:?}",
            etf_path.display()
        ));
    }
    if let Some(rest) = parts[1].strip_prefix("error:") {
        return Err(format!("probe error for {}: {rest}", etf_path.display()));
    }
    // Fixture name is the parent directory's basename.
    let fixture = etf_path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    if parts[1] != "analysis" || parts.len() < 4 {
        return Err(format!(
            "unrecognised cprof probe line for {}: {line:?}",
            etf_path.display()
        ));
    }

    let total_call_count: u64 = parts[2]
        .parse()
        .map_err(|e| format!("invalid total_call_count in {fixture}: {e}"))?;
    let mod_block = parts[3];

    let modules = parse_cprof_modules(mod_block, &fixture)?;

    Ok(CprofOracleEntry::Analysis {
        fixture,
        total_call_count,
        modules,
    })
}

/// Parse the per-module block from the probe line.
///
/// Format: `mod1|count1|mfa1=c1,...;mod2|count2|...`
/// Empty string -> no modules (empty case).
fn parse_cprof_modules(block: &str, fixture: &str) -> Result<Vec<CprofOracleModule>, String> {
    if block.trim().is_empty() {
        return Ok(Vec::new());
    }
    block
        .split(';')
        .map(|mod_str| parse_cprof_module(mod_str.trim(), fixture))
        .collect()
}

fn parse_cprof_module(s: &str, fixture: &str) -> Result<CprofOracleModule, String> {
    // Format: `module|mod_call_count|mfa1=c1,...`
    let mut parts = s.splitn(3, '|');
    let module = parts
        .next()
        .ok_or_else(|| format!("module entry missing name in {fixture}: {s:?}"))?
        .to_string();
    let mod_call_count: u64 = parts
        .next()
        .ok_or_else(|| format!("module entry missing count in {fixture}: {s:?}"))?
        .parse()
        .map_err(|e| format!("invalid mod_call_count in {fixture}: {e}"))?;
    let func_str = parts.next().unwrap_or("");
    let top_funcs = parse_cprof_funcs(func_str, fixture)?;

    Ok(CprofOracleModule {
        module,
        mod_call_count,
        top_funcs,
    })
}

/// Parse `mfa1=c1,mfa2=c2,...` into `Vec<(String, u64)>`.
fn parse_cprof_funcs(s: &str, fixture: &str) -> Result<Vec<(String, u64)>, String> {
    if s.is_empty() {
        return Ok(Vec::new());
    }
    s.split(',')
        .map(|entry| {
            // mfa_string=count
            let eq_pos = entry
                .find('=')
                .ok_or_else(|| format!("func entry missing '=' in {fixture}: {entry:?}"))?;
            let mfa = entry[..eq_pos].to_string();
            let count: u64 = entry[eq_pos + 1..]
                .parse()
                .map_err(|e| format!("invalid func count in {fixture}: {e}"))?;
            Ok((mfa, count))
        })
        .collect()
}

// ===========================================================================
// gen-ets-snapshot-fixtures / gen-ets-snapshot-oracle
// ===========================================================================
//
// Two commands:
//
//   gen-ets-snapshot-fixtures -- runs an escript that calls ets:new +
//                                ets:insert + ets:tab2file for five
//                                curated scenarios, writing each
//                                snapshot.ets into a named subdirectory.
//   gen-ets-snapshot-oracle   -- runs oracles/ets-snapshot/probe.erl over
//                                each fixture and writes ets_oracle.toml.

const ETS_SNAPSHOT_FIXTURE_DIR_REL: &str = "crates/rizer-ets-snapshot/tests/fixtures";
const ETS_SNAPSHOT_PROBE_REL: &str = "oracles/ets-snapshot/probe.erl";
const ETS_SNAPSHOT_ORACLE_REL: &str = "../rizer-ets-snapshot/tests/fixtures/ets_oracle.toml";

/// Fixture scenario directory names. Each maps to a `<name>/snapshot.ets` file.
const ETS_SNAPSHOT_FIXTURE_NAMES: &[&str] = &[
    "set-typical",
    "ordered-set-typical",
    "bag-typical",
    "empty-set",
    "named-table",
];

/// Erlang escript that generates the five ETS snapshot fixtures.
///
/// Invoked as: `escript <script> <scenario> <dest_dir>`
///
/// Each scenario:
///   1. Creates a new ETS table with `ets:new/2`.
///   2. Inserts deterministic rows with `ets:insert/2`.
///   3. Dumps to `<dest_dir>/snapshot.ets` with `ets:tab2file/3`.
///
/// All table data is deterministic -- no random keys, no time-of-day
/// values. Named tables use stable atoms; unnamed tables are referenced
/// only by the `tid()` returned by `ets:new/2`, so the `id` field in
/// the header will differ across regenerations (it is a reference) but
/// all other fields are stable.
const ETS_SNAPSHOT_GEN_ERL: &str = r#"#!/usr/bin/env escript
%%! -noshell
%%
%% gen_ets_snapshot_fixtures.erl -- generate ETS snapshot fixtures.
%%
%% Invoked as: escript <script> <scenario> <dest_dir>
%%
%% Scenarios:
%%   set_typical       -- set table, default options, 3 rows {1..3, value}.
%%   ordered_set_typical -- ordered_set, 3 rows, extended_info=[object_count,md5sum].
%%   bag_typical       -- bag table, 4 rows (some shared keys).
%%   empty_set         -- empty set table.
%%   named_table       -- named_table=true, 2 rows.

main([Scenario, DestDir]) ->
    ok = filelib:ensure_dir(DestDir ++ "/"),
    OutFile = filename:join(DestDir, "snapshot.ets"),
    %% Remove any prior file so regeneration is byte-deterministic.
    case file:delete(OutFile) of
        ok -> ok;
        {error, enoent} -> ok
    end,
    run(list_to_atom(Scenario), OutFile),
    ok.

run(set_typical, OutFile) ->
    Tab = ets:new(set_typical_table, [set, {keypos, 1}]),
    ets:insert(Tab, [{1, alpha}, {2, beta}, {3, gamma}]),
    ok = ets:tab2file(Tab, OutFile),
    ets:delete(Tab);

run(ordered_set_typical, OutFile) ->
    Tab = ets:new(ordered_set_typical_table,
                  [ordered_set, {keypos, 1}]),
    ets:insert(Tab, [{1, alpha}, {2, beta}, {3, gamma}]),
    ok = ets:tab2file(Tab, OutFile,
                      [{extended_info, [object_count, md5sum]}]),
    ets:delete(Tab);

run(bag_typical, OutFile) ->
    Tab = ets:new(bag_typical_table, [bag, {keypos, 1}]),
    ets:insert(Tab, [
        {one, alpha},
        {one, beta},
        {two, gamma},
        {three, delta}
    ]),
    ok = ets:tab2file(Tab, OutFile),
    ets:delete(Tab);

run(empty_set, OutFile) ->
    Tab = ets:new(empty_set_table, [set, {keypos, 1}]),
    ok = ets:tab2file(Tab, OutFile),
    ets:delete(Tab);

run(named_table, OutFile) ->
    Tab = ets:new(named_snapshot_table,
                  [set, named_table, {keypos, 1}]),
    ets:insert(Tab, [{key_a, value_1}, {key_b, value_2}]),
    ok = ets:tab2file(Tab, OutFile),
    ets:delete(Tab).
"#;

/// Generate all five ETS snapshot fixture files.
pub fn gen_ets_snapshot_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(ETS_SNAPSHOT_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let script_path = tmpdir.path().join("gen_ets_snapshot_fixtures.erl");
    fs::write(&script_path, ETS_SNAPSHOT_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    // (scenario atom name, directory name)
    let scenarios: &[(&str, &str)] = &[
        ("set_typical", "set-typical"),
        ("ordered_set_typical", "ordered-set-typical"),
        ("bag_typical", "bag-typical"),
        ("empty_set", "empty-set"),
        ("named_table", "named-table"),
    ];

    for (scenario, dirname) in scenarios {
        let dest_dir = fixtures_dest.join(dirname);
        if dest_dir.exists() {
            fs::remove_dir_all(&dest_dir)
                .map_err(|e| format!("removing prior {}: {e}", dest_dir.display()))?;
        }
        fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("creating {}: {e}", dest_dir.display()))?;

        let dest_str = dest_dir
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 dest path: {dest_dir:?}"))?
            .to_string();

        eprintln!("gen-ets-snapshot-fixtures: generating {scenario} -> {dirname} ...");
        let status = Command::new("escript")
            .arg(&script_path)
            .arg(scenario)
            .arg(&dest_str)
            .current_dir(tmpdir.path())
            .status()
            .map_err(|e| format!("spawning escript for {scenario}: {e}"))?;
        if !status.success() {
            return Err(format!(
                "escript exited non-zero for scenario {scenario} (exit {})",
                status.code().unwrap_or(-1)
            ));
        }
        let ets_file = dest_dir.join("snapshot.ets");
        if !ets_file.exists() {
            return Err(format!(
                "escript did not produce snapshot.ets for {scenario} at {}",
                ets_file.display()
            ));
        }
        eprintln!("  wrote {}", ets_file.display());
    }

    eprintln!(
        "gen-ets-snapshot-fixtures: wrote {} fixtures to {} (OTP {release})",
        scenarios.len(),
        fixtures_dest.display(),
    );
    Ok(())
}

#[derive(Serialize)]
struct EtsSnapshotOracleEntry {
    fixture: String,
    name: String,
    kind: String,
    protection: String,
    named_table: bool,
    keypos: u32,
    size: u64,
    major_version: u32,
    minor_version: u32,
    extended_info: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trailer_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trailer_md5_hex: Option<String>,
}

/// Regenerate the rizer-ets-snapshot differential oracle.
pub fn gen_ets_snapshot_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dir = workspace_root.join(ETS_SNAPSHOT_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(ETS_SNAPSHOT_PROBE_REL);
    let output = xtask_dir.join(ETS_SNAPSHOT_ORACLE_REL);

    if !probe.exists() {
        return Err(format!("probe not found at {}", probe.display()));
    }

    let release = otp_release()?;

    // Each fixture is a directory containing snapshot.ets.
    let fixture_paths: Vec<std::path::PathBuf> = ETS_SNAPSHOT_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name).join("snapshot.ets"))
        .collect();

    for path in &fixture_paths {
        if !path.exists() {
            return Err(format!(
                "ETS snapshot fixture {} missing; run `cargo xtask gen-ets-snapshot-fixtures` first",
                path.display()
            ));
        }
    }

    let stdin_lines: Vec<String> = fixture_paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {p:?}"))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<EtsSnapshotOracleEntry> = fixture_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_ets_snapshot_oracle_line(p, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# ets_oracle.toml -- committed differential oracle for rizer-ets-snapshot\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-ets-snapshot-fixtures\n\
         #   cargo xtask gen-ets-snapshot-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/ets-snapshot/probe.erl\n\
         # Fixtures:    crates/rizer-ets-snapshot/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   fixture        -- fixture directory name\n\
         #   name           -- table name atom string\n\
         #   kind           -- \"set\" | \"bag\" | \"duplicate_bag\" | \"ordered_set\"\n\
         #   protection     -- \"public\" | \"protected\" | \"private\"\n\
         #   named_table    -- true | false\n\
         #   keypos         -- 1-based key position\n\
         #   size           -- object count at dump start\n\
         #   major_version  -- file format major version\n\
         #   minor_version  -- file format minor version\n\
         #   extended_info  -- list of \"object_count\" / \"md5sum\" strings\n\
         #   trailer_count  -- count from trailer (optional)\n\
         #   trailer_md5_hex -- md5 hex from trailer (optional)\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-ets-snapshot-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

/// Parse one TSV line from the ets-snapshot probe into an oracle entry.
///
/// Format:
///   fixture\tname\tkind\tprotection\tnamed_table\tkeypos\tsize\tmajor\tminor\textended_info\ttrailer_count\ttrailer_md5_hex
fn parse_ets_snapshot_oracle_line(
    fixture_path: &std::path::Path,
    line: &str,
) -> Result<EtsSnapshotOracleEntry, String> {
    let fixture = fixture_path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() < 12 {
        return Err(format!(
            "probe output for {fixture} has {} fields, expected 12: {line:?}",
            parts.len()
        ));
    }

    if let Some(rest) = parts[1].strip_prefix("error:") {
        return Err(format!("probe error for {fixture}: {rest}"));
    }

    let name = parts[1].to_string();
    let kind = parts[2].to_string();
    let protection = parts[3].to_string();
    let named_table: bool = parts[4] == "true";
    let keypos: u32 = parts[5]
        .parse()
        .map_err(|e| format!("keypos parse error for {fixture}: {e}"))?;
    let size: u64 = parts[6]
        .parse()
        .map_err(|e| format!("size parse error for {fixture}: {e}"))?;
    let major_version: u32 = parts[7]
        .parse()
        .map_err(|e| format!("major_version parse error for {fixture}: {e}"))?;
    let minor_version: u32 = parts[8]
        .parse()
        .map_err(|e| format!("minor_version parse error for {fixture}: {e}"))?;
    let extended_info: Vec<String> = if parts[9].is_empty() {
        Vec::new()
    } else {
        parts[9].split(',').map(|s| s.to_string()).collect()
    };
    let trailer_count: Option<u64> = if parts[10].is_empty() {
        None
    } else {
        Some(
            parts[10]
                .parse()
                .map_err(|e| format!("trailer_count parse error for {fixture}: {e}"))?,
        )
    };
    let trailer_md5_hex: Option<String> = if parts[11].trim_end_matches('\n').is_empty() {
        None
    } else {
        Some(parts[11].trim_end_matches('\n').to_string())
    };

    Ok(EtsSnapshotOracleEntry {
        fixture,
        name,
        kind,
        protection,
        named_table,
        keypos,
        size,
        major_version,
        minor_version,
        extended_info,
        trailer_count,
        trailer_md5_hex,
    })
}

/// Regenerate the rizer-crashdump-diff digest fixture.
///
/// Runs the `gen_digest` test binary's `generate` case (marked `#[ignore]`)
/// which writes `crates/rizer-crashdump-diff/tests/fixtures/diff_expected.toml`.
/// No OTP toolchain required; uses the already-committed dump fixtures.
pub fn gen_crashdump_diff_fixtures() -> Result<(), String> {
    let status = Command::new("cargo")
        .args([
            "test",
            "--package",
            "rizer-crashdump-diff",
            "--test",
            "gen_digest",
            "--",
            "generate",
            "--ignored",
        ])
        .status()
        .map_err(|e| format!("failed to spawn cargo: {e}"))?;

    if !status.success() {
        return Err(format!(
            "gen_crashdump_diff_fixtures failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }

    eprintln!("gen-crashdump-diff-fixtures: ok");
    Ok(())
}

/// Regenerate the rizer-crashdump-resolver digest fixture.
///
/// Runs the `gen_digest` test binary's `generate` case (marked
/// `#[ignore]`) which writes
/// `crates/rizer-crashdump-resolver/tests/fixtures/resolver_expected.toml`.
/// No OTP toolchain required; uses the already-committed dump fixtures.
pub fn gen_crashdump_resolver_fixtures() -> Result<(), String> {
    let status = Command::new("cargo")
        .args([
            "test",
            "--package",
            "rizer-crashdump-resolver",
            "--test",
            "gen_digest",
            "--",
            "generate",
            "--ignored",
        ])
        .status()
        .map_err(|e| format!("failed to spawn cargo: {e}"))?;

    if !status.success() {
        return Err(format!(
            "gen_crashdump_resolver_fixtures failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }

    eprintln!("gen-crashdump-resolver-fixtures: ok");
    Ok(())
}

// ===========================================================================
// gen-cover-fixtures / gen-cover-oracle
// ===========================================================================

const COVER_FIXTURE_DIR_REL: &str = "crates/rizer-cover/tests/fixtures";
const COVER_PROBE_REL: &str = "oracles/cover/probe.erl";
const COVER_ORACLE_REL: &str = "../rizer-cover/tests/fixtures/cover_oracle.toml";

const COVER_FIXTURE_NAMES: &[&str] = &["empty", "single-module", "multi-module"];

/// Erlang escript that drives `cover` to produce `.coverdata` fixture
/// files. Invoked once per scenario.
///
/// For each scenario the escript:
///   1. Writes one or more `.erl` source files to the destination dir.
///   2. `cover:start()`, `cover:compile/1` on each source.
///   3. Runs a deterministic workload that fires bumps at known
///      counts.
///   4. `cover:export/1` to `<dest>/cover.coverdata`.
///
/// The `empty` scenario calls `cover:start()` with no compiled
/// modules and exports immediately -- expected output is a 0-byte
/// file.
const COVER_GEN_ERL: &str = r#"#!/usr/bin/env escript
%%! -noshell
%%
%% gen_cover_fixtures.erl -- generate cover .coverdata fixtures
%%
%% Invoked as: escript <script> <scenario> <dest_dir>

main([Scenario, DestDir]) ->
    ok = filelib:ensure_dir(DestDir ++ "/"),
    %% Use a separate tmpdir for worker .erl sources so only the
    %% cover.coverdata fixture lands in the committed fixture dir.
    {ok, TmpDir} = file_tmpdir("rizer_cover_gen"),
    try
        run(list_to_atom(Scenario), TmpDir, DestDir)
    after
        rm_rf(TmpDir)
    end,
    ok.

file_tmpdir(Prefix) ->
    Pid = os:getpid(),
    Name = lists:flatten(io_lib:format("~s_~s_~p", [Prefix, Pid, erlang:unique_integer([positive])])),
    Path = filename:join("/tmp", Name),
    %% ensure_dir creates parent dirs; we still need the leaf.
    ok = filelib:ensure_dir(Path ++ "/"),
    case file:make_dir(Path) of
        ok -> {ok, Path};
        {error, eexist} -> {ok, Path};
        Other -> Other
    end.

rm_rf(Path) ->
    case filelib:is_dir(Path) of
        true ->
            {ok, Files} = file:list_dir(Path),
            [rm_rf(filename:join(Path, F)) || F <- Files],
            file:del_dir(Path);
        false ->
            file:delete(Path)
    end.

%% ---- empty: cover started, no modules compiled ------------------
run(empty, _TmpDir, DestDir) ->
    {ok, _} = cover:start(),
    ok = cover:export(filename:join(DestDir, "cover.coverdata")),
    cover:stop();

%% ---- single-module: one worker, deterministic workload ----------
run('single-module', TmpDir, DestDir) ->
    Src = write_worker(TmpDir, worker_a, worker_a_src()),
    {ok, _} = cover:start(),
    {ok, worker_a} = cover:compile(Src, []),
    %% Workload: each call to run/1 enters once, calls double/1 twice
    %% per iteration. The exact counts come out in the bumps and
    %% become the oracle's load-bearing data.
    [worker_a:run(3) || _ <- lists:seq(1, 5)],
    ok = cover:export(filename:join(DestDir, "cover.coverdata")),
    cover:stop();

%% ---- multi-module: two workers ----------------------------------
run('multi-module', TmpDir, DestDir) ->
    SrcA = write_worker(TmpDir, worker_a, worker_a_src()),
    SrcB = write_worker(TmpDir, worker_b, worker_b_src()),
    {ok, _} = cover:start(),
    {ok, worker_a} = cover:compile(SrcA, []),
    {ok, worker_b} = cover:compile(SrcB, []),
    [worker_a:run(2) || _ <- lists:seq(1, 3)],
    [worker_b:greet(hello) || _ <- lists:seq(1, 4)],
    ok = cover:export(filename:join(DestDir, "cover.coverdata")),
    cover:stop().

%% ---- worker-source generators -----------------------------------

worker_a_src() ->
    <<"-module(worker_a).\n"
      "-export([run/1, double/1]).\n"
      "run(0) -> 0;\n"
      "run(N) when N > 0 ->\n"
      "    A = double(N),\n"
      "    B = double(A),\n"
      "    A + B + run(N - 1).\n"
      "double(X) -> X * 2.\n">>.

worker_b_src() ->
    <<"-module(worker_b).\n"
      "-export([greet/1]).\n"
      "greet(hello) -> say(\"hi\");\n"
      "greet(_) -> say(\"unknown\").\n"
      "say(S) -> length(S).\n">>.

write_worker(DestDir, Module, Src) ->
    Path = filename:join(DestDir, atom_to_list(Module) ++ ".erl"),
    ok = file:write_file(Path, Src),
    Path.
"#;

pub fn gen_cover_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(COVER_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let script_path = tmpdir.path().join("gen_cover_fixtures.erl");
    fs::write(&script_path, COVER_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    for scenario in COVER_FIXTURE_NAMES {
        let dest_dir = fixtures_dest.join(scenario);
        if dest_dir.exists() {
            fs::remove_dir_all(&dest_dir)
                .map_err(|e| format!("removing prior {}: {e}", dest_dir.display()))?;
        }
        fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("creating {}: {e}", dest_dir.display()))?;
        let dest_str = dest_dir
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 dest path: {dest_dir:?}"))?
            .to_string();
        eprintln!("gen-cover-fixtures: generating {scenario} ...");
        let status = Command::new("escript")
            .arg(&script_path)
            .arg(scenario)
            .arg(&dest_str)
            .current_dir(tmpdir.path())
            .status()
            .map_err(|e| format!("spawning escript for {scenario}: {e}"))?;
        if !status.success() {
            return Err(format!(
                "escript exited non-zero for scenario {scenario} (exit {})",
                status.code().unwrap_or(-1)
            ));
        }
    }

    eprintln!(
        "gen-cover-fixtures: wrote {} fixtures to {} (OTP {release})",
        COVER_FIXTURE_NAMES.len(),
        fixtures_dest.display(),
    );
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum CoverOracleEntry {
    #[serde(rename = "cover")]
    Cover {
        fixture: String,
        bump_count: u64,
        bumps: Vec<CoverOracleBump>,
    },
}

#[derive(Serialize)]
struct CoverOracleBump {
    module: String,
    function: String,
    arity: u32,
    clause: u32,
    line: u32,
    count: u64,
}

pub fn gen_cover_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();
    let fixtures_dir = workspace_root.join(COVER_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(COVER_PROBE_REL);
    let output = xtask_dir.join(COVER_ORACLE_REL);

    if !probe.exists() {
        return Err(format!("probe not found at {}", probe.display()));
    }

    let release = otp_release()?;

    let coverdata_paths: Vec<PathBuf> = COVER_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name).join("cover.coverdata"))
        .collect();

    for path in &coverdata_paths {
        if !path.exists() {
            return Err(format!(
                "cover fixture {} missing; run `cargo xtask gen-cover-fixtures` first",
                path.display()
            ));
        }
    }

    let stdin_lines: Vec<String> = coverdata_paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {p:?}"))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<CoverOracleEntry> = coverdata_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_cover_oracle_line(p, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# cover_oracle.toml -- committed differential oracle for rizer-cover\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-cover-fixtures\n\
         #   cargo xtask gen-cover-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/cover/probe.erl\n\
         # Fixtures:    crates/rizer-cover/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   kind = \"cover\" -- one per fixture; fields:\n\
         #     fixture, bump_count,\n\
         #     bumps: list of {{module, function, arity, clause, line, count}}\n\
         #     bumps are sorted lex by (module, function, arity, clause, line)\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-cover-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

fn parse_cover_oracle_line(path: &Path, line: &str) -> Result<CoverOracleEntry, String> {
    let parts: Vec<&str> = line.splitn(4, '\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "probe line too short for {}: {line:?}",
            path.display()
        ));
    }
    if let Some(rest) = parts[1].strip_prefix("error:") {
        return Err(format!("probe error for {}: {rest}", path.display()));
    }

    let fixture = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    if parts[1] != "cover" || parts.len() < 4 {
        return Err(format!(
            "unrecognised cover probe line for {}: {line:?}",
            path.display()
        ));
    }

    let bump_count: u64 = parts[2].parse().map_err(|e| {
        format!(
            "bump count parse for {}: {} -- value was {:?}",
            path.display(),
            e,
            parts[2]
        )
    })?;

    let bumps_block = parts[3];
    let bumps = if bumps_block.is_empty() {
        Vec::new()
    } else {
        bumps_block
            .split(';')
            .map(|piece| parse_cover_bump_piece(path, piece))
            .collect::<Result<_, _>>()?
    };

    if bumps.len() as u64 != bump_count {
        return Err(format!(
            "bump_count mismatch for {}: declared {} but parsed {}",
            path.display(),
            bump_count,
            bumps.len()
        ));
    }

    Ok(CoverOracleEntry::Cover {
        fixture,
        bump_count,
        bumps,
    })
}

fn parse_cover_bump_piece(path: &Path, piece: &str) -> Result<CoverOracleBump, String> {
    let fields: Vec<&str> = piece.split('|').collect();
    if fields.len() != 6 {
        return Err(format!(
            "bump piece {:?} for {} has {} fields, expected 6",
            piece,
            path.display(),
            fields.len()
        ));
    }
    let parse_u32 = |s: &str, name: &str| -> Result<u32, String> {
        s.parse().map_err(|e| {
            format!(
                "bump.{name} parse for {}: {} -- value was {:?}",
                path.display(),
                e,
                s
            )
        })
    };
    let parse_u64 = |s: &str, name: &str| -> Result<u64, String> {
        s.parse().map_err(|e| {
            format!(
                "bump.{name} parse for {}: {} -- value was {:?}",
                path.display(),
                e,
                s
            )
        })
    };
    Ok(CoverOracleBump {
        module: fields[0].to_string(),
        function: fields[1].to_string(),
        arity: parse_u32(fields[2], "arity")?,
        clause: parse_u32(fields[3], "clause")?,
        line: parse_u32(fields[4], "line")?,
        count: parse_u64(fields[5], "count")?,
    })
}

// ===========================================================================
// gen-msacc-fixtures / gen-msacc-oracle
// ===========================================================================

const MSACC_FIXTURE_DIR_REL: &str = "crates/rizer-msacc/tests/fixtures";
const MSACC_PROBE_REL: &str = "oracles/msacc/probe.erl";
const MSACC_ORACLE_REL: &str = "../rizer-msacc/tests/fixtures/msacc_oracle.toml";

const MSACC_FIXTURE_NAMES: &[&str] = &["typical-data", "typical-stats"];

const MSACC_GEN_ERL: &str = r#"#!/usr/bin/env escript
%%! -noshell
%%
%% gen_msacc_fixtures.erl -- generate msacc fixture ETF files.
%%
%% Invoked as: escript <script> <scenario> <dest_dir>
%%
%% Writes term_to_binary(...) bytes to <dest_dir>/msacc.etf.

main([Scenario, DestDir]) ->
    ok = filelib:ensure_dir(DestDir ++ "/"),
    %% Enable msacc and run a deterministic workload that exercises
    %% multiple states across schedulers.
    erlang:system_flag(microstate_accounting, true),
    erlang:system_flag(microstate_accounting, reset),
    workload(),
    %% Disable so the snapshot does not keep moving while we read.
    erlang:system_flag(microstate_accounting, false),
    %% msacc:stats/0 returns the canonical wrapped msacc_data form
    %% (each thread map carries `'$type' => msacc_data`); this is
    %% what the type spec at lib/runtime_tools/src/msacc.erl lines
    %% 100-102 documents and what `from_file/1` expects to round-
    %% trip. The raw `erlang:statistics(microstate_accounting)`
    %% BIF returns threads WITHOUT the `$type` wrapper; that lower-
    %% level form is intentionally not the crate's input shape.
    Term = case list_to_atom(Scenario) of
        'typical-data' -> msacc:stats();
        'typical-stats' -> msacc:stats(realtime, msacc:stats())
    end,
    Path = filename:join(DestDir, "msacc.etf"),
    ok = file:write_file(Path, term_to_binary(Term)),
    ok.

workload() ->
    %% Spawn ~16 worker processes that each spin and sleep briefly.
    %% Aim is to put time into emulator/sleep/gc states. We use tiny
    %% `sleep(1)`s to avoid burning CI time -- counter VALUES are
    %% non-deterministic anyway and the oracle compares shape.
    Self = self(),
    Pids = [spawn(fun() -> worker(Self, N) end) || N <- lists:seq(1, 16)],
    [receive {done, P} -> ok end || P <- Pids],
    ok.

worker(Parent, _N) ->
    %% Each worker: a couple of GCs + brief sleep.
    L = [erlang:make_ref() || _ <- lists:seq(1, 100)],
    erlang:garbage_collect(),
    timer:sleep(1),
    erlang:garbage_collect(),
    _ = length(L),
    Parent ! {done, self()}.
"#;

pub fn gen_msacc_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(MSACC_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let script_path = tmpdir.path().join("gen_msacc_fixtures.erl");
    fs::write(&script_path, MSACC_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    for scenario in MSACC_FIXTURE_NAMES {
        let dest_dir = fixtures_dest.join(scenario);
        if dest_dir.exists() {
            fs::remove_dir_all(&dest_dir)
                .map_err(|e| format!("removing prior {}: {e}", dest_dir.display()))?;
        }
        fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("creating {}: {e}", dest_dir.display()))?;
        let dest_str = dest_dir
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 dest path: {dest_dir:?}"))?
            .to_string();
        eprintln!("gen-msacc-fixtures: generating {scenario} ...");
        let status = Command::new("escript")
            .arg(&script_path)
            .arg(scenario)
            .arg(&dest_str)
            .current_dir(tmpdir.path())
            .status()
            .map_err(|e| format!("spawning escript for {scenario}: {e}"))?;
        if !status.success() {
            return Err(format!(
                "escript exited non-zero for scenario {scenario} (exit {})",
                status.code().unwrap_or(-1)
            ));
        }
    }

    eprintln!(
        "gen-msacc-fixtures: wrote {} fixtures to {} (OTP {release})",
        MSACC_FIXTURE_NAMES.len(),
        fixtures_dest.display(),
    );
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum MsaccOracleEntry {
    #[serde(rename = "msacc")]
    Msacc {
        fixture: String,
        msacc_kind: String,
        thread_count: u32,
        type_histogram: Vec<(String, u32)>,
        state_keys: Vec<String>,
    },
}

pub fn gen_msacc_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();
    let fixtures_dir = workspace_root.join(MSACC_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(MSACC_PROBE_REL);
    let output = xtask_dir.join(MSACC_ORACLE_REL);

    if !probe.exists() {
        return Err(format!("probe not found at {}", probe.display()));
    }

    let release = otp_release()?;

    let etf_paths: Vec<PathBuf> = MSACC_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name).join("msacc.etf"))
        .collect();

    for path in &etf_paths {
        if !path.exists() {
            return Err(format!(
                "msacc fixture {} missing; run `cargo xtask gen-msacc-fixtures` first",
                path.display()
            ));
        }
    }

    let stdin_lines: Vec<String> = etf_paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {p:?}"))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<MsaccOracleEntry> = etf_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_msacc_oracle_line(p, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# msacc_oracle.toml -- committed differential oracle for rizer-msacc\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-msacc-fixtures\n\
         #   cargo xtask gen-msacc-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/msacc/probe.erl\n\
         # Fixtures:    crates/rizer-msacc/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   kind = \"msacc\" -- one per fixture; fields:\n\
         #     fixture, msacc_kind (data|stats), thread_count,\n\
         #     type_histogram: [(thread_type, count)] lex-sorted,\n\
         #     state_keys: distinct state atoms across all threads,\n\
         #                 lex-sorted.\n\
         #   Counter VALUES are not compared (run-to-run drift); the\n\
         #   oracle compares structural shape only.\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-msacc-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

fn parse_msacc_oracle_line(path: &Path, line: &str) -> Result<MsaccOracleEntry, String> {
    let parts: Vec<&str> = line.splitn(6, '\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "probe line too short for {}: {line:?}",
            path.display()
        ));
    }
    if let Some(rest) = parts[1].strip_prefix("error:") {
        return Err(format!("probe error for {}: {rest}", path.display()));
    }
    let fixture = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    if parts[1] != "msacc" || parts.len() < 6 {
        return Err(format!(
            "unrecognised msacc probe line for {}: {line:?}",
            path.display()
        ));
    }

    let msacc_kind = parts[2].to_string();
    let thread_count: u32 = parts[3].parse().map_err(|e| {
        format!(
            "thread_count parse for {}: {} -- value was {:?}",
            path.display(),
            e,
            parts[3]
        )
    })?;

    let type_histogram = if parts[4].is_empty() {
        Vec::new()
    } else {
        parts[4]
            .split(',')
            .map(|piece| {
                let mut it = piece.splitn(2, ':');
                let t = it
                    .next()
                    .ok_or_else(|| format!("type_histogram piece missing label: {piece:?}"))?;
                let n_str = it
                    .next()
                    .ok_or_else(|| format!("type_histogram piece missing count: {piece:?}"))?;
                let n: u32 = n_str
                    .parse()
                    .map_err(|e| format!("type_histogram count parse for {piece:?}: {e}"))?;
                Ok::<_, String>((t.to_string(), n))
            })
            .collect::<Result<_, _>>()?
    };

    let state_keys = if parts[5].is_empty() {
        Vec::new()
    } else {
        parts[5].split(',').map(|s| s.to_string()).collect()
    };

    Ok(MsaccOracleEntry::Msacc {
        fixture,
        msacc_kind,
        thread_count,
        type_histogram,
        state_keys,
    })
}

// ===========================================================================
// rizer-instrument
// ===========================================================================

const INSTRUMENT_FIXTURE_DIR_REL: &str = "crates/rizer-instrument/tests/fixtures";
const INSTRUMENT_PROBE_REL: &str = "oracles/instrument/probe.erl";
const INSTRUMENT_ORACLE_REL: &str = "../rizer-instrument/tests/fixtures/instrument_oracle.toml";

/// (scenario_name, kind, options-erl-source) tuples driving the
/// fixture-gen escript. The Erlang source for `Options` is spliced
/// directly into the call -- intentional, the values come from this
/// trusted const, never user input.
const INSTRUMENT_FIXTURES: &[(&str, &str, &str)] = &[
    (
        "allocations-default",
        "allocations",
        "#{histogram_start => 128, histogram_width => 18}",
    ),
    (
        "allocations-narrow",
        "allocations",
        "#{histogram_start => 64, histogram_width => 8}",
    ),
    (
        "carriers-default",
        "carriers",
        "#{histogram_start => 512, histogram_width => 14}",
    ),
];

const INSTRUMENT_GEN_ERL: &str = r##"#!/usr/bin/env escript
%%! +Muatags true
%%
%% gen_instrument_fixtures.erl -- generate instrument fixture ETF files.
%%
%% Invoked as: escript <script> <scenario> <kind> <options_erl> <dest_dir>
%%
%% `<options_erl>` is an Erlang map literal (e.g.
%% "#{histogram_start => 128, histogram_width => 18}") that is parsed
%% via erl_scan/erl_parse/erl_eval. The escript sets `+Muatags true`
%% via the leading `%%!` line so the alloc_util allocators tag blocks
%% with origin atoms; without that flag instrument:allocations/1
%% returns {error, not_enabled}.

main([Scenario, Kind, OptionsSrc, DestDir]) ->
    ok = filelib:ensure_dir(DestDir ++ "/"),
    Options = parse_options(OptionsSrc),
    %% Smoke-check the runtime actually has allocator tagging enabled.
    %% Without `+Muatags true` (set via the `%%!` line above) the BIF
    %% returns {error, not_enabled} and the captured fixture would be
    %% useless. Fail loudly here so a future maintainer regenerating
    %% on a non-tagging build does not silently commit an empty oracle.
    case instrument:allocations() of
        {ok, _} -> ok;
        Err -> erlang:error({instrument_not_tagged, Err})
    end,
    %% Brief workload to exercise allocators.
    workload(),
    Term = call_instrument(list_to_atom(Kind), Options),
    Path = filename:join(DestDir, "instrument.etf"),
    ok = file:write_file(Path, term_to_binary(Term)),
    io:format("scenario ~s kind ~s wrote ~s~n", [Scenario, Kind, Path]),
    ok.

call_instrument(allocations, Options) -> instrument:allocations(Options);
call_instrument(carriers, Options) -> instrument:carriers(Options).

parse_options(Src) ->
    {ok, Tokens, _} = erl_scan:string(Src ++ "."),
    {ok, ExprList} = erl_parse:parse_exprs(Tokens),
    {value, Value, _} = erl_eval:exprs(ExprList, []),
    Value.

workload() ->
    %% Spawn a handful of workers that allocate binaries and ETS
    %% tables briefly. Aim is enough variety to populate per-origin
    %% block-type histograms; counter values are not compared.
    Self = self(),
    Pids = [spawn(fun() -> worker(Self, N) end) || N <- lists:seq(1, 8)],
    [receive {done, P} -> ok end || P <- Pids],
    ok.

worker(Parent, _N) ->
    Bins = [crypto:strong_rand_bytes(256) || _ <- lists:seq(1, 32)],
    Tab = ets:new(rizer_instrument_workload, [set, public]),
    [ets:insert(Tab, {K, B}) || {K, B} <- lists:zip(lists:seq(1, length(Bins)), Bins)],
    ets:delete(Tab),
    erlang:garbage_collect(),
    _ = length(Bins),
    Parent ! {done, self()}.
"##;

pub fn gen_instrument_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(INSTRUMENT_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let script_path = tmpdir.path().join("gen_instrument_fixtures.erl");
    fs::write(&script_path, INSTRUMENT_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    for (scenario, kind, options_src) in INSTRUMENT_FIXTURES {
        let dest_dir = fixtures_dest.join(scenario);
        if dest_dir.exists() {
            fs::remove_dir_all(&dest_dir)
                .map_err(|e| format!("removing prior {}: {e}", dest_dir.display()))?;
        }
        fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("creating {}: {e}", dest_dir.display()))?;
        let dest_str = dest_dir
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 dest path: {dest_dir:?}"))?
            .to_string();
        eprintln!("gen-instrument-fixtures: generating {scenario} ({kind}) ...");
        let status = Command::new("escript")
            .arg(&script_path)
            .arg(scenario)
            .arg(kind)
            .arg(options_src)
            .arg(&dest_str)
            .current_dir(tmpdir.path())
            .status()
            .map_err(|e| format!("spawning escript for {scenario}: {e}"))?;
        if !status.success() {
            return Err(format!(
                "escript exited non-zero for scenario {scenario} (exit {})",
                status.code().unwrap_or(-1)
            ));
        }
    }

    eprintln!(
        "gen-instrument-fixtures: wrote {} fixtures to {} (OTP {release})",
        INSTRUMENT_FIXTURES.len(),
        fixtures_dest.display(),
    );
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum InstrumentOracleEntry {
    #[serde(rename = "instrument_allocations")]
    Allocations {
        fixture: String,
        histogram_start: u64,
        histogram_width: u32,
        // Lower bound -- absolute origin count drifts run-to-run
        // since which NIFs have lazy-loaded varies. Parser is
        // expected to surface at least this many origins.
        origin_count_min: u32,
        // Whether the BIF reported any unscanned bytes. Absolute
        // value drifts; the bool only flips when the scanner had
        // to bail out, which is presence-flag information the
        // parser must round-trip.
        unscanned_seen: bool,
        // Set of distinct block-type atoms observed across all
        // origins. Stable for a given OTP version; new entries
        // appear in nearly every minor release.
        block_types: Vec<String>,
    },
    #[serde(rename = "instrument_carriers")]
    Carriers {
        fixture: String,
        histogram_start: u64,
        histogram_width: u32,
        // Lower bound; absolute carrier count drifts with
        // allocator state at scan time.
        carrier_count_min: u32,
        // Set of allocator atoms observed. For a non-trivial
        // workload on a default OTP build this matches the full
        // alloc_util_allocators set.
        allocator_types: Vec<String>,
        // Block-type atom set extracted from each carrier's
        // per-type Allocations list. By OTP convention these
        // atoms come from the alloc_num_atoms table (allocator
        // names), so they overlap with `allocator_types` by
        // design (see instrument.erl:280 type spec).
        block_types: Vec<String>,
    },
}

pub fn gen_instrument_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();
    let fixtures_dir = workspace_root.join(INSTRUMENT_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(INSTRUMENT_PROBE_REL);
    let output = xtask_dir.join(INSTRUMENT_ORACLE_REL);

    if !probe.exists() {
        return Err(format!("probe not found at {}", probe.display()));
    }

    let release = otp_release()?;

    let etf_paths: Vec<PathBuf> = INSTRUMENT_FIXTURES
        .iter()
        .map(|(name, _, _)| fixtures_dir.join(name).join("instrument.etf"))
        .collect();

    for path in &etf_paths {
        if !path.exists() {
            return Err(format!(
                "instrument fixture {} missing; run `cargo xtask gen-instrument-fixtures` first",
                path.display()
            ));
        }
    }

    let stdin_lines: Vec<String> = etf_paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {p:?}"))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<InstrumentOracleEntry> = etf_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_instrument_oracle_line(p, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# instrument_oracle.toml -- committed differential oracle for rizer-instrument\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-instrument-fixtures\n\
         #   cargo xtask gen-instrument-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/instrument/probe.erl\n\
         # Fixtures:    crates/rizer-instrument/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   kind = \"instrument_allocations\":\n\
         #     fixture, histogram_start, histogram_width,\n\
         #     origin_count_min (lower bound; absolute drifts with NIF lazy-load),\n\
         #     unscanned_seen (boolean -- absolute byte value drifts),\n\
         #     block_types (lex-sorted distinct atoms across all origins).\n\
         #   kind = \"instrument_carriers\":\n\
         #     fixture, histogram_start, histogram_width,\n\
         #     carrier_count_min (lower bound; absolute drifts with allocator state),\n\
         #     allocator_types (lex-sorted),\n\
         #     block_types (lex-sorted; per OTP convention these come from the\n\
         #                  alloc_num_atoms table so they overlap with allocator_types).\n\
         #   The probe also asserts every histogram tuple in a fixture has the same\n\
         #   width; mismatches raise rather than silently sample one slot.\n\
         #   Counter / size VALUES are not compared.\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-instrument-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

fn parse_instrument_oracle_line(path: &Path, line: &str) -> Result<InstrumentOracleEntry, String> {
    let parts: Vec<&str> = line.splitn(7, '\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "probe line too short for {}: {line:?}",
            path.display()
        ));
    }
    if let Some(rest) = parts[1].strip_prefix("error:") {
        return Err(format!("probe error for {}: {rest}", path.display()));
    }

    let fixture = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    if parts.len() < 7 {
        return Err(format!(
            "instrument probe line missing columns for {}: {line:?}",
            path.display()
        ));
    }

    let histogram_start: u64 = parts[2].parse().map_err(|e| {
        format!(
            "histogram_start parse for {}: {e} -- value was {:?}",
            path.display(),
            parts[2]
        )
    })?;
    let histogram_width: u32 = parts[3].parse().map_err(|e| {
        format!(
            "histogram_width parse for {}: {e} -- value was {:?}",
            path.display(),
            parts[3]
        )
    })?;
    let count_field: u32 = parts[4].parse().map_err(|e| {
        format!(
            "count parse for {}: {e} -- value was {:?}",
            path.display(),
            parts[4]
        )
    })?;

    let split_atoms = |s: &str| -> Vec<String> {
        if s.is_empty() {
            Vec::new()
        } else {
            s.split(',').map(|x| x.to_string()).collect()
        }
    };

    match parts[1] {
        "instrument_allocations" => {
            let unscanned_seen = match parts[5] {
                "true" => true,
                "false" => false,
                other => {
                    return Err(format!(
                        "unscanned_seen parse for {}: not true/false -- value was {other:?}",
                        path.display(),
                    ));
                }
            };
            Ok(InstrumentOracleEntry::Allocations {
                fixture,
                histogram_start,
                histogram_width,
                origin_count_min: count_field,
                unscanned_seen,
                block_types: split_atoms(parts[6]),
            })
        }
        "instrument_carriers" => Ok(InstrumentOracleEntry::Carriers {
            fixture,
            histogram_start,
            histogram_width,
            carrier_count_min: count_field,
            allocator_types: split_atoms(parts[5]),
            block_types: split_atoms(parts[6]),
        }),
        other => Err(format!(
            "unrecognised instrument probe kind for {}: {other:?}",
            path.display()
        )),
    }
}
