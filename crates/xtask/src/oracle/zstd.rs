//! `gen-zstd-oracle` subcommand: FULL regenerator for the committed zstd
//! oracle. Drives the pinned OTP's own `zstd` module over every committed
//! entry and authors each entry's expected fields from what OTP returned.
//!
//! # What it authors
//!
//! - `kind = "frame"`: `frame_hex` is
//!   `iolist_to_binary(zstd:compress(Input[, Options]))`, and the seven
//!   `frame_*` fields are `zstd:get_frame_header/1` over that same frame.
//! - `kind = "parameter"`: `expected` is OTP's `~p` rendering of
//!   `zstd:get_parameter/2` after the entry's optional `set_parameter/3`, or of
//!   the `{Class, Reason}` the call raised.
//! - `kind = "dict"`: `expected` is `~p` of `zstd:get_dict_id/1`.
//!
//! Every other field (`name`, `kind`, `input_hex`, `input_repeat`, `options`,
//! `context`, `key`, `set_key`, `set_value`, `dict_hex`), the file header, and
//! every comment block are read through verbatim, so a no-op regeneration is
//! byte-identical and the verify path can compare byte-for-byte.
//!
//! # Why the frame bytes are an input, not an assertion
//!
//! DREAM links its own libzstd, whose framing decisions differ from the one OTP
//! bundles. The oracle therefore never asserts that DREAM's compressor emits
//! OTP's bytes; it captures OTP's frame so the consuming test can assert the
//! parts that are exactly reproducible -- that DREAM's decompress NIF loop
//! recovers the original plaintext from it, and that DREAM's
//! `get_frame_header_nif` reads the same header out of it.
//!
//! # Toolchain-less skip
//!
//! The generator needs mise and the pinned OTP. Without them it reports the
//! missing toolchain rather than rewriting the committed file from nothing.

use std::collections::HashMap;

use super::{mise_available, mise_in_workspace, verify_resolved_otp_version, workspace_root};

/// The committed zstd oracle path, relative to the workspace root.
const ZSTD_ORACLE_REL: &str = "crates/dreamvm-bif-zstd/tests/oracles/zstd_oracle.toml";

/// One parsed oracle entry: the curated fields the generator needs to build
/// this entry's Erlang expression.
struct ZstdEntry {
    name: String,
    kind: String,
    // kind = "frame"
    input_hex: String,
    input_repeat: u64,
    options: String,
    // kind = "parameter"
    context: String,
    key: String,
    set_key: String,
    set_value: String,
    // kind = "dict"
    dict_hex: String,
}

/// Everything OTP said about one entry, keyed by the authored field name.
type Captured = HashMap<usize, HashMap<String, String>>;

/// Parse the committed oracle's `[[entries]]` into the curated fields.
///
/// A malformed entry is a hard error: the committed file is the generator's own
/// input, so a missing field means the skeleton is wrong rather than that OTP
/// is unavailable.
fn parse_entries(committed: &str) -> Result<Vec<ZstdEntry>, String> {
    let value: toml::Value =
        toml::from_str(committed).map_err(|e| format!("parsing committed zstd oracle: {e}"))?;
    let raw_entries = value
        .get("entries")
        .and_then(|v| v.as_array())
        .ok_or("committed zstd oracle has no [[entries]] array")?;

    // Every field below the two required ones is optional: each entry kind
    // carries only the inputs it needs, and an absent field is an empty string.
    let str_field = |raw: &toml::Value, name: &str| -> String {
        raw.get(name)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };

    let mut entries = Vec::with_capacity(raw_entries.len());
    for raw in raw_entries {
        let name = raw
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or("entry missing string field \"name\"")?;
        let kind = raw
            .get("kind")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| format!("entry {name:?} missing string field \"kind\""))?;
        entries.push(ZstdEntry {
            input_hex: str_field(raw, "input_hex"),
            input_repeat: raw
                .get("input_repeat")
                .and_then(toml::Value::as_integer)
                .unwrap_or(1)
                .max(1) as u64,
            options: str_field(raw, "options"),
            context: str_field(raw, "context"),
            key: str_field(raw, "key"),
            set_key: str_field(raw, "set_key"),
            set_value: str_field(raw, "set_value"),
            dict_hex: str_field(raw, "dict_hex"),
            name,
            kind,
        });
    }
    Ok(entries)
}

/// Regenerate the zstd oracle TOML from the pinned OTP and write it.
///
/// # Errors
///
/// Returns an error when mise or the pinned OTP is unavailable, when `erl`
/// fails, when the committed file cannot be parsed or read, or when the
/// rewritten file cannot be written.
pub fn gen_zstd_oracle() -> Result<(), String> {
    let (toml, otp_version, n) = build_zstd_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(ZSTD_ORACLE_REL);
    std::fs::write(&oracle_path, toml)
        .map_err(|e| format!("writing {}: {e}", oracle_path.display()))?;

    eprintln!(
        "gen-zstd-oracle: regenerated {} from OTP {otp_version} ({n} entries driven)",
        oracle_path.display(),
    );
    Ok(())
}

/// Verify the committed zstd oracle WITHOUT mutating it.
///
/// Regenerates the oracle TOML in memory from the pinned OTP and compares it
/// byte-for-byte against the committed file. This is the mode `gen-all-oracles`
/// runs, so the aggregate sweep leaves the worktree clean (ADR 0008).
///
/// # Errors
///
/// Returns an error describing the drift when the regenerated file differs from
/// the committed one, or when the toolchain or committed file is unavailable.
pub(crate) fn verify_zstd_oracle() -> Result<(), String> {
    let (regenerated, otp_version, _n) = build_zstd_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(ZSTD_ORACLE_REL);
    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;

    if committed == regenerated {
        eprintln!(
            "gen-zstd-oracle (verify): {} matches OTP {otp_version} -- ok",
            oracle_path.display()
        );
        Ok(())
    } else {
        Err(format!(
            "zstd oracle drift: regenerating from OTP {otp_version} produces a \
             file that differs from the committed {}. Run `cargo xtask \
             gen-zstd-oracle` to refresh it, then review the diff (ADR 0008).",
            oracle_path.display()
        ))
    }
}

/// Drive the pinned OTP over every committed entry and render the oracle TOML
/// in memory. Returns `(toml, otp_version, entry_count)`. Spawns `erl` once and
/// writes nothing; both the write and verify paths build on this.
fn build_zstd_oracle_toml() -> Result<(String, String, usize), String> {
    let workspace_root = workspace_root()?;
    if !mise_available(&workspace_root) {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let otp_version = verify_resolved_otp_version(&workspace_root)?;
    let oracle_path = workspace_root.join(ZSTD_ORACLE_REL);

    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;
    let entries = parse_entries(&committed)?;
    let captured = drive_entries(&workspace_root, &entries)?;
    let toml = render_toml(&committed, &entries, &captured)?;
    Ok((toml, otp_version, entries.len()))
}

/// The Erlang prelude every driver program shares: hex codecs and a flat `~p`
/// renderer that never wraps (so one captured value is one transcript line).
const PRELUDE: &str = "HexDecode = fun(Hex) -> \
       list_to_binary([list_to_integer([A,B], 16) || <<A,B>> <= list_to_binary(Hex)]) end, \
     Hex = fun(B) -> lists:flatten([io_lib:format(\"~2.16.0b\",[X]) || <<X>> <= B]) end, \
     Fmt = fun(T) -> lists:flatten(io_lib:format(\"~0p\", [T])) end, ";

/// Build the Erlang statement that captures one `kind = "frame"` entry.
fn frame_program(idx: usize, e: &ZstdEntry) -> String {
    let compress = if e.options.is_empty() {
        format!("zstd:compress(In{idx})")
    } else {
        format!("zstd:compress(In{idx}, {})", e.options)
    };
    format!(
        "In{idx} = binary:copy(HexDecode(\"{hex}\"), {repeat}), \
         F{idx} = iolist_to_binary({compress}), \
         io:format(\"{idx}|frame_hex|~s~n\", [Hex(F{idx})]), \
         {{ok, H{idx}}} = zstd:get_frame_header(F{idx}), \
         io:format(\"{idx}|frame_content_size|~s~n\", \
                   [Fmt(maps:get(frameContentSize, H{idx}))]), \
         io:format(\"{idx}|frame_window_size|~s~n\", [Fmt(maps:get(windowSize, H{idx}))]), \
         io:format(\"{idx}|frame_block_size_max|~s~n\", [Fmt(maps:get(blockSizeMax, H{idx}))]), \
         io:format(\"{idx}|frame_header_size|~s~n\", [Fmt(maps:get(headerSize, H{idx}))]), \
         io:format(\"{idx}|frame_dict_id|~s~n\", [Fmt(maps:get(dictID, H{idx}))]), \
         io:format(\"{idx}|frame_checksum_flag|~s~n\", [Fmt(maps:get(checksumFlag, H{idx}))]), \
         io:format(\"{idx}|frame_type|~s~n\", [Fmt(maps:get(frameType, H{idx}))]), ",
        hex = e.input_hex,
        repeat = e.input_repeat,
    )
}

/// Build the Erlang statement that captures one `kind = "parameter"` entry.
///
/// The set and the read share one `try`: OTP raises from `set_parameter/3` for
/// a bad value and from `get_parameter/2` for an unknown key, and the entry
/// records whichever one fired.
fn parameter_program(idx: usize, e: &ZstdEntry) -> String {
    let set = if e.set_key.is_empty() {
        String::new()
    } else {
        format!(
            "zstd:set_parameter(C{idx}, {}, {}), ",
            e.set_key, e.set_value
        )
    };
    format!(
        "{{ok, C{idx}}} = zstd:context({context}), \
         R{idx} = try {set}zstd:get_parameter(C{idx}, {key}) \
                  catch Cl{idx}:Rs{idx} -> {{Cl{idx}, Rs{idx}}} end, \
         io:format(\"{idx}|expected|~s~n\", [Fmt(R{idx})]), ",
        context = e.context,
        key = e.key,
    )
}

/// Build the Erlang statement that captures one `kind = "dict"` entry.
fn dict_program(idx: usize, e: &ZstdEntry) -> String {
    format!(
        "io:format(\"{idx}|expected|~s~n\", \
                   [Fmt(zstd:get_dict_id(HexDecode(\"{hex}\")))]), ",
        hex = e.dict_hex,
    )
}

/// Run every entry through a single `erl -noshell` program and collect the
/// authored values, keyed by entry index and then by field name.
fn drive_entries(
    workspace_root: &std::path::Path,
    entries: &[ZstdEntry],
) -> Result<Captured, String> {
    let mut prog = String::from(PRELUDE);
    for (idx, e) in entries.iter().enumerate() {
        match e.kind.as_str() {
            "frame" => prog.push_str(&frame_program(idx, e)),
            "parameter" => prog.push_str(&parameter_program(idx, e)),
            "dict" => prog.push_str(&dict_program(idx, e)),
            other => {
                return Err(format!("entry {:?} has unknown kind {other:?}", e.name));
            }
        }
    }
    prog.push_str("halt(0).");

    let out = mise_in_workspace(workspace_root)
        .args(["exec", "--", "erl", "-noshell", "-eval", &prog])
        .output()
        .map_err(|e| format!("spawning erl -noshell for zstd oracle generation: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut captured: Captured = HashMap::new();
    for line in stdout.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, '|');
        let (Some(idx_str), Some(field), Some(value)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(format!("unparseable transcript line: {line:?}"));
        };
        let idx: usize = idx_str
            .parse()
            .map_err(|_| format!("transcript line {line:?} has a non-numeric index"))?;
        captured
            .entry(idx)
            .or_default()
            .insert(field.to_string(), value.to_string());
    }
    Ok(captured)
}

/// The authored fields each entry kind owns, in the order they appear in the
/// committed file.
fn authored_fields(kind: &str) -> &'static [&'static str] {
    match kind {
        "frame" => &[
            "frame_hex",
            "frame_content_size",
            "frame_window_size",
            "frame_block_size_max",
            "frame_header_size",
            "frame_dict_id",
            "frame_checksum_flag",
            "frame_type",
        ],
        _ => &["expected"],
    }
}

/// Re-emit the committed file, replacing each entry's authored fields with the
/// values OTP produced. Entries are matched to their capture by position: the
/// renderer counts `[[entries]]` blocks by their `name = ` line.
fn render_toml(
    committed: &str,
    entries: &[ZstdEntry],
    captured: &Captured,
) -> Result<String, String> {
    let mut out = String::with_capacity(committed.len());
    let mut cur_idx: Option<usize> = None;

    for line in committed.lines() {
        let trimmed = line.trim_start();

        if trimmed.starts_with("name = \"") {
            cur_idx = Some(cur_idx.map_or(0, |i| i + 1));
        }

        if let Some(idx) = cur_idx
            && let Some(entry) = entries.get(idx)
            && let Some(field) = authored_fields(&entry.kind)
                .iter()
                .find(|f| trimmed.starts_with(&format!("{f} = ")))
        {
            let value = captured
                .get(&idx)
                .and_then(|fields| fields.get(*field))
                .ok_or_else(|| format!("entry {:?}: no OTP capture for {field}", entry.name))?;
            let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
            out.push_str(&format!("{field} = \"{escaped}\"\n"));
            continue;
        }

        out.push_str(line);
        out.push('\n');
    }

    Ok(out)
}
