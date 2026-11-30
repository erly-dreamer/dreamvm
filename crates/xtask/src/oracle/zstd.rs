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

use crate::bounded::run_command_bounded;

use super::{mise_in_workspace, read_oracle_preamble, verify_oracle_output, write_oracle_output};

/// The committed zstd oracle path, relative to the workspace root.
const ZSTD_ORACLE_REL: &str = "crates/dreamvm-bif-crypto/tests/oracles/zstd_oracle.toml";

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

/// Wall-clock bound for the one reference `erl` run.
const ERL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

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
    write_oracle_output(
        "gen-zstd-oracle",
        ZSTD_ORACLE_REL,
        &toml,
        &otp_version,
        &format!("{n} entries driven"),
    )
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
    verify_oracle_output(
        "gen-zstd-oracle",
        "zstd",
        ZSTD_ORACLE_REL,
        &regenerated,
        &otp_version,
    )
}

/// Drive the pinned OTP over every committed entry and render the oracle TOML
/// in memory. Returns `(toml, otp_version, entry_count)`. Spawns `erl` once and
/// writes nothing; both the write and verify paths build on this.
fn build_zstd_oracle_toml() -> Result<(String, String, usize), String> {
    let (workspace_root, otp_version, committed) = read_oracle_preamble(ZSTD_ORACLE_REL)?;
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

    collect_transcript(
        entries,
        mise_in_workspace(workspace_root).args(["exec", "--", "erl", "-noshell", "-eval", &prog]),
        ERL_TIMEOUT,
    )
}

/// Run the reference command under a wall-clock bound and parse what it printed.
fn collect_transcript(
    entries: &[ZstdEntry],
    command: &mut std::process::Command,
    timeout: std::time::Duration,
) -> Result<Captured, String> {
    let out = run_command_bounded(command, timeout)
        .map_err(|e| format!("erl -noshell for zstd oracle generation: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    parse_transcript(entries, &String::from_utf8_lossy(&out.stdout))
}

/// Parse the `idx|field|value` transcript, rejecting anything the plan did not ask for.
fn parse_transcript(entries: &[ZstdEntry], stdout: &str) -> Result<Captured, String> {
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
        let Some(entry) = entries.get(idx) else {
            return Err(format!("transcript line {line:?} names no planned entry"));
        };
        if !authored_fields(&entry.kind).contains(&field) {
            return Err(format!(
                "entry {:?}: transcript captured unplanned field {field:?}",
                entry.name
            ));
        }
        if captured
            .entry(idx)
            .or_default()
            .insert(field.to_string(), value.to_string())
            .is_some()
        {
            return Err(format!(
                "entry {:?}: transcript captured {field:?} twice",
                entry.name
            ));
        }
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
/// values OTP produced. Entries are matched to their capture by position: each
/// `[[entries]]` header opens the next entry, and only keys directly in that
/// table count. A nested table such as `[entries.extra]` closes it, so a key of
/// the same name there is left alone.
fn render_toml(
    committed: &str,
    entries: &[ZstdEntry],
    captured: &Captured,
) -> Result<String, String> {
    let mut out = String::with_capacity(committed.len());
    let mut cur_idx: Option<usize> = None;
    let mut in_entry_table = false;
    let mut seen: Vec<&str> = Vec::new();
    let mut rendered = 0usize;

    for line in committed.lines() {
        let trimmed = line.trim_start();

        if trimmed.starts_with('[') {
            in_entry_table = trimmed.starts_with("[[entries]]");
            if in_entry_table {
                cur_idx = Some(cur_idx.map_or(0, |i| i + 1));
                seen.clear();
            }
        } else if in_entry_table
            && let Some(idx) = cur_idx
            && let Some(entry) = entries.get(idx)
            && let Some((key, _)) = trimmed.split_once(" = ")
            && let Some(field) = authored_fields(&entry.kind)
                .iter()
                .find(|&&f| f == key.trim())
        {
            if seen.contains(field) {
                return Err(format!("entry {:?}: `{field}` appears twice", entry.name));
            }
            seen.push(field);
            let value = captured
                .get(&idx)
                .and_then(|fields| fields.get(*field))
                .ok_or_else(|| format!("entry {:?}: no OTP capture for {field}", entry.name))?;
            let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
            out.push_str(&format!("{field} = \"{escaped}\"\n"));
            rendered += 1;
            continue;
        }

        out.push_str(line);
        out.push('\n');
    }

    let planned: usize = entries.iter().map(|e| authored_fields(&e.kind).len()).sum();
    if rendered != planned {
        return Err(format!(
            "rendered {rendered} of {planned} planned authored fields; an entry in the \
             committed oracle lacks a field its kind owns"
        ));
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(kind: &str) -> ZstdEntry {
        ZstdEntry {
            name: "e".into(),
            kind: kind.into(),
            input_hex: String::new(),
            input_repeat: 0,
            options: String::new(),
            context: String::new(),
            key: String::new(),
            set_key: String::new(),
            set_value: String::new(),
            dict_hex: String::new(),
        }
    }

    #[test]
    fn the_transcript_rejects_replaced_unplanned_and_unknown_records() {
        let entries = [entry("dict")];
        assert!(parse_transcript(&entries, "0|expected|1\n").is_ok());
        let err = parse_transcript(&entries, "0|expected|1\n0|expected|2\n").expect_err("twice");
        assert!(err.contains("twice"), "{err}");
        let err = parse_transcript(&entries, "0|frame_hex|ff\n").expect_err("unplanned field");
        assert!(err.contains("unplanned field"), "{err}");
        let err = parse_transcript(&entries, "1|expected|1\n").expect_err("no such entry");
        assert!(err.contains("no planned entry"), "{err}");
    }

    #[test]
    fn rendering_fails_when_the_committed_entry_lacks_an_authored_field() {
        let entries = [entry("dict")];
        let captured = parse_transcript(&entries, "0|expected|9\n").expect("parses");
        let ok = render_toml(
            "[[entries]]\nname = \"e\"\nexpected = \"0\"\n",
            &entries,
            &captured,
        );
        assert!(ok.expect("renders").contains("expected = \"9\""));
        let err = render_toml("[[entries]]\nname = \"e\"\n", &entries, &captured)
            .expect_err("missing field");
        assert!(err.contains("0 of 1"), "{err}");
    }

    #[test]
    fn a_nested_table_key_does_not_stand_in_for_the_entrys_own_field() {
        let entries = [entry("dict")];
        let captured = parse_transcript(&entries, "0|expected|9\n").expect("parses");
        let nested = "[[entries]]\nname = \"e\"\n[entries.extra]\nexpected = \"0\"\n";
        let err = render_toml(nested, &entries, &captured).expect_err("expected is in extra");
        assert!(err.contains("0 of 1"), "{err}");
    }

    #[test]
    fn the_committed_oracle_renders_every_entry_from_its_own_table() {
        let root = crate::workspace::workspace_root().expect("workspace root");
        let text = std::fs::read_to_string(root.join(ZSTD_ORACLE_REL)).expect("oracle");
        let entries = parse_entries(&text).expect("entries");
        let mut transcript = String::new();
        for (idx, e) in entries.iter().enumerate() {
            for field in authored_fields(&e.kind) {
                transcript.push_str(&format!("{idx}|{field}|v\n"));
            }
        }
        let captured = parse_transcript(&entries, &transcript).expect("parses");
        render_toml(&text, &entries, &captured).expect("renders");
        // The same file with an extra table spliced in before the last `expected`.
        let at = text.rfind("expected = ").expect("last expected");
        let spliced = format!("{}[entries.extra]\n{}", &text[..at], &text[at..]);
        assert!(render_toml(&spliced, &entries, &captured).is_err());
    }

    #[test]
    fn a_reference_run_that_outlasts_its_deadline_is_killed_and_reported() {
        let started = std::time::Instant::now();
        let err = collect_transcript(
            &[entry("dict")],
            std::process::Command::new("sleep").arg("30"),
            std::time::Duration::from_millis(200),
        )
        .expect_err("the child outlasts the deadline");
        assert!(err.contains("timed out"), "{err}");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }
}
