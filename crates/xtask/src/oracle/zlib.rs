//! `gen-zlib-oracle` subcommand: fully regenerate the deterministic subset of
//! the committed zlib oracle by driving the pinned OTP over each compression
//! entry's `input_hex`, and read error entries through verbatim.
//!
//! # What it does
//!
//! Like `gen-crypto-oracle` (and unlike the legacy spot-check it replaced),
//! this generator drives the pinned OTP over the *entire committed input set*
//! and rewrites the `compressed_hex` field in
//! `crates/dreamvm-bif-erlang/tests/oracles/zlib_oracle.toml` from OTP's
//! actual binary output -- the generator, not a human, authors every
//! compression byte sequence. That satisfies the ADR 0008 amendment
//! ("Generator must regenerate; a narrow `curated` carve-out is the only
//! exception").
//!
//! zlib compression is a pure function of its inputs (same algorithm, same
//! level, same implementation in OTP's linked zlib), so a no-op regeneration
//! is byte-identical.
//!
//! # Entry types
//!
//! - `function = "compress"` / `"gzip"` / `"zip"`: have an `input_hex` field.
//!   The generator calls `zlib:compress/gzip/zip(<<input>>)` via `erl -noshell`
//!   and re-authors `compressed_hex` from OTP's output.
//! - `function = "uncompress"` / `"gunzip"` / `"unzip"`: are derived from the
//!   compression entries (the committed `compressed_hex` is already the OTP
//!   output from the corresponding compress/gzip/zip call). Read through
//!   verbatim -- they are implicitly regenerated when their paired compression
//!   entry is.
//! - Error entries (`expected_exception` present, no `input_hex`): curated
//!   (the exception type and reason atom are OTP-stable and not driven by the
//!   compression path). Read through verbatim.
//!
//! # Byte-stable provenance
//!
//! The `[provenance].generated_at` timestamp is read through from the committed
//! file and re-emitted verbatim, so a no-op regeneration is byte-identical (no
//! spurious timestamp churn) and the verify mode -- used by `gen-all-oracles`
//! -- can compare byte-for-byte. Bump it deliberately when the OTP pin changes.

use super::{mise_available, mise_in_workspace, verify_resolved_otp_version, workspace_root};

/// The committed zlib oracle path, relative to the workspace root.
const ZLIB_ORACLE_REL: &str = "crates/dreamvm-bif-erlang/tests/oracles/zlib_oracle.toml";

/// Which compression functions produce new bytes (and therefore need to drive OTP).
const COMPRESSION_FUNS: &[&str] = &["compress", "gzip", "zip"];

/// A parsed oracle entry (only the fields the generator needs).
struct ZlibEntry {
    name: String,
    /// One of: compress, uncompress, gzip, gunzip, zip, unzip.
    function: String,
    /// Hex-encoded raw (uncompressed) input. Present for compression entries;
    /// empty for decompression-only and error entries.
    input_hex: Option<String>,
}

impl ZlibEntry {
    /// True if this entry is a compression entry the generator should drive.
    fn is_compression(&self) -> bool {
        COMPRESSION_FUNS.contains(&self.function.as_str()) && self.input_hex.is_some()
    }
}

struct ZlibFile {
    entries: Vec<ZlibEntry>,
}

/// Parse the committed oracle's `[[entries]]` into the fields the generator
/// needs. A malformed entry is a hard error (the committed file is the
/// generator's own input).
fn parse_entries(committed: &str) -> Result<ZlibFile, String> {
    let value: toml::Value =
        toml::from_str(committed).map_err(|e| format!("parsing committed zlib oracle: {e}"))?;
    let raw_entries = value
        .get("entries")
        .and_then(|v| v.as_array())
        .ok_or("committed zlib oracle has no [[entries]] array")?;

    let mut entries = Vec::with_capacity(raw_entries.len());
    for raw in raw_entries {
        let name = raw
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or("entry missing string field \"name\"")?;
        let function = raw
            .get("function")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| format!("entry {name:?} missing string field \"function\""))?;
        // `input_hex` is present only for compression entries (and some
        // decompression entries that pair with a compression one). Absent means
        // this is a pure error entry.
        let input_hex = raw
            .get("input_hex")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        entries.push(ZlibEntry {
            name,
            function,
            input_hex,
        });
    }
    Ok(ZlibFile { entries })
}

/// Regenerate the zlib oracle TOML from the pinned OTP and write it.
pub fn gen_zlib_oracle() -> Result<(), String> {
    let (toml, otp_version, n) = build_zlib_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(ZLIB_ORACLE_REL);
    std::fs::write(&oracle_path, toml)
        .map_err(|e| format!("writing {}: {e}", oracle_path.display()))?;

    eprintln!(
        "gen-zlib-oracle: regenerated {} from OTP {otp_version} ({n} compression entries driven)",
        oracle_path.display(),
    );
    Ok(())
}

/// Verify the committed zlib oracle WITHOUT mutating it.
///
/// Regenerates the oracle TOML in memory from the pinned OTP and compares it
/// byte-for-byte against the committed file. Returns an error (describing the
/// drift) if they differ, but never writes. This is the mode `gen-all-oracles`
/// uses so the aggregate sweep leaves the worktree clean (ADR 0008).
pub fn verify_zlib_oracle() -> Result<(), String> {
    let (regenerated, otp_version, _n) = build_zlib_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(ZLIB_ORACLE_REL);
    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;

    if committed == regenerated {
        eprintln!(
            "gen-zlib-oracle (verify): {} matches OTP {otp_version} -- ok",
            oracle_path.display()
        );
        Ok(())
    } else {
        Err(format!(
            "zlib oracle drift: regenerating from OTP {otp_version} produces a \
             file that differs from the committed {}. Run `cargo xtask \
             gen-zlib-oracle` to refresh it, then review the diff (ADR 0008).",
            oracle_path.display()
        ))
    }
}

/// Drive the pinned OTP over every compression entry and render the oracle
/// TOML in memory. Returns `(toml, otp_version, compression_entry_count)`.
/// Spawns `erl` once but writes nothing -- both the write and verify paths
/// build on this.
fn build_zlib_oracle_toml() -> Result<(String, String, usize), String> {
    let workspace_root = workspace_root()?;
    if !mise_available(&workspace_root) {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let otp_version = verify_resolved_otp_version(&workspace_root)?;
    let oracle_path = workspace_root.join(ZLIB_ORACLE_REL);

    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;
    let parsed = parse_entries(&committed)?;

    let captured = drive_entries(&workspace_root, &parsed)?;

    let toml = render_toml(&committed, &parsed, &captured)?;
    let n = captured.len();
    Ok((toml, otp_version, n))
}

/// Drive every compression entry's `input_hex` through a single `erl -noshell`
/// program and record OTP's compressed output keyed by the entry's *position*
/// in the full entry list.
///
/// The program decodes each `input_hex` from a hex literal into a binary,
/// calls the appropriate `zlib:Function/1`, and hex-encodes the result.
/// Prints `"IDX|<hex>"` per compression entry.
fn drive_entries(
    workspace_root: &std::path::Path,
    parsed: &ZlibFile,
) -> Result<std::collections::HashMap<usize, String>, String> {
    // The hex decoder we embed in the OTP program. Decodes a hex string
    // (provided as a binary literal) into a binary.
    let hex_decode_fn = "HexDecode = fun(Hex) -> \
           list_to_binary([list_to_integer([A,B], 16) || <<A,B>> <= list_to_binary(Hex)]) \
         end, ";
    let hex_encode_fn =
        "Hex = fun(B) -> lists:flatten([io_lib:format(\"~2.16.0b\",[X]) || <<X>> <= B]) end, ";

    let mut prog = String::new();
    prog.push_str(hex_decode_fn);
    prog.push_str(hex_encode_fn);

    let mut n_compression = 0usize;
    for (idx, e) in parsed.entries.iter().enumerate() {
        if !e.is_compression() {
            continue;
        }
        n_compression += 1;
        let input_hex = e.input_hex.as_deref().unwrap_or("");
        let fun = &e.function;
        // zlib:Function(HexDecode(<<"input_hex">>))
        prog.push_str(&format!(
            "io:format(\"{idx}|~s~n\", [Hex(zlib:{fun}(HexDecode(\"{input_hex}\")))]), ",
        ));
    }

    if n_compression == 0 {
        // Nothing to drive; return empty map.
        return Ok(std::collections::HashMap::new());
    }

    prog.push_str("halt(0).");

    let out = mise_in_workspace(workspace_root)
        .args(["exec", "--", "erl", "-noshell", "-eval", &prog])
        .output()
        .map_err(|e| format!("spawning erl -noshell for zlib oracle generation: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);

    let mut captured: std::collections::HashMap<usize, String> = std::collections::HashMap::new();
    for line in stdout.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let (idx_str, hex) = line
            .split_once('|')
            .ok_or_else(|| format!("unparseable transcript line: {line:?}"))?;
        let idx: usize = idx_str
            .parse()
            .map_err(|_| format!("transcript line {line:?} has a non-numeric index"))?;
        captured.insert(idx, hex.to_string());
    }
    Ok(captured)
}

/// Re-emit the committed file, substituting each compression entry's
/// `compressed_hex` with OTP's authored output. The header, comment blocks,
/// entry skeletons, error entries, and decompression entries are read through
/// verbatim, so a no-op regeneration is byte-stable except for
/// `compressed_hex` lines authored from OTP.
///
/// Entries are matched to their OTP capture by *position* (not name): the
/// renderer counts `[[entries]]` blocks (one per `name = ` line) and uses that
/// index into `parsed.entries`.
fn render_toml(
    committed: &str,
    parsed: &ZlibFile,
    captured: &std::collections::HashMap<usize, String>,
) -> Result<String, String> {
    let mut out = String::with_capacity(committed.len());
    let mut cur_idx: Option<usize> = None;

    for line in committed.lines() {
        let trimmed = line.trim_start();

        if trimmed.starts_with("name = \"") {
            cur_idx = Some(cur_idx.map_or(0, |i| i + 1));
        }

        if let Some(idx) = cur_idx
            && let Some(entry) = parsed.entries.get(idx)
            && entry.is_compression()
            && trimmed.starts_with("compressed_hex = ")
        {
            let name = &entry.name;
            let hex = captured
                .get(&idx)
                .ok_or_else(|| format!("entry {name:?}: no OTP capture for compressed_hex"))?;
            out.push_str(&format!("compressed_hex = \"{hex}\"\n"));
            continue;
        }

        out.push_str(line);
        out.push('\n');
    }

    Ok(out)
}
