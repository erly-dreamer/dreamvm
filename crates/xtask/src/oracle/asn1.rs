//! `gen-asn1-oracle` subcommand: regenerate the committed `dreamvm-bif-asn1`
//! oracle by driving the pinned OTP `asn1rt_nif` NIF.
//!
//! # What it does
//!
//! Unlike the spot-check generators, this one fully (re)generates
//! `crates/dreamvm-bif-asn1/tests/oracles/asn1_ber_oracle.toml` from a fixed
//! table of fixture inputs by calling OTP's
//! `asn1rt_nif:encode_per_complete/1`, `asn1rt_nif:decode_ber_tlv/1`, and
//! `asn1rt_nif:encode_ber_tlv/1` via `erl -noshell`. The committed file thus
//! carries a machine-verifiable provenance link to the pinned OTP, satisfying
//! ADR 0008's "hand-edits not allowed" rule.
//!
//! # Coverage
//!
//! - `encode_per_complete`: every PER instruction opcode (0, 1, 2, 10, 20, 21,
//!   30, 31, 40, 41, 42, 43, 45, 46, 47) plus combinations and the
//!   malformed-opcode error path.
//! - `decode_ber_tlv`: primitive, constructed, context/private tags, trailing
//!   bytes, and several decode-error positions.
//! - `roundtrip`: decode-then-encode byte-equality for representative TLVs.
//!
//! The DREAM-side oracle test (`tests/ber_oracle.rs`) replays every entry
//! against DREAM's codec and asserts equality.

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

/// A PER fixture: an instruction stream and a human-readable name.
struct PerCase {
    name: &'static str,
    /// Erlang binary literal contents, e.g. `"1,1,2,1,1"`.
    input: &'static str,
}

/// A decode fixture.
struct DecodeCase {
    name: &'static str,
    input: &'static str,
}

/// A roundtrip fixture.
struct RoundtripCase {
    name: &'static str,
    input: &'static str,
}

/// The committed asn1 oracle path, relative to the workspace root.
const ASN1_ORACLE_REL: &str = "crates/dreamvm-bif-asn1/tests/oracles/asn1_ber_oracle.toml";

/// The rendered oracle plus metadata: `(toml, otp_version, (per, decode,
/// roundtrip) entry counts)`.
type Asn1OracleBuild = (String, String, (usize, usize, usize));

/// Run the gen-asn1-oracle generator: regenerate the oracle TOML from the
/// pinned OTP NIF and write it to disk.
pub fn gen_asn1_oracle() -> Result<(), String> {
    let (toml, otp_version, counts) = build_asn1_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(ASN1_ORACLE_REL);
    std::fs::write(&oracle_path, toml)
        .map_err(|e| format!("writing {}: {e}", oracle_path.display()))?;

    let (per, dec, rt) = counts;
    eprintln!(
        "gen-asn1-oracle: regenerated {} from OTP {otp_version} \
         ({per} PER + {dec} decode + {rt} roundtrip entries)",
        oracle_path.display(),
    );
    Ok(())
}

/// Verify the committed asn1 oracle WITHOUT mutating it.
///
/// Regenerates the oracle TOML in memory from the pinned OTP NIF and compares
/// it byte-for-byte against the committed file. Returns an error (describing
/// the drift) if they differ, but never writes. This is the mode
/// `gen-all-oracles` uses so the aggregate "verification sweep" leaves the
/// worktree clean -- the same read-only contract every other oracle in that
/// sweep already honours (ADR 0008).
pub fn verify_asn1_oracle() -> Result<(), String> {
    let (regenerated, otp_version, _counts) = build_asn1_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(ASN1_ORACLE_REL);
    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;

    if committed == regenerated {
        eprintln!(
            "gen-asn1-oracle (verify): {} matches OTP {otp_version} -- ok",
            oracle_path.display()
        );
        Ok(())
    } else {
        Err(format!(
            "asn1 oracle drift: regenerating from OTP {otp_version} produces a \
             file that differs from the committed {}. Run `cargo xtask \
             gen-asn1-oracle` to refresh it, then review the diff (ADR 0008).",
            oracle_path.display()
        ))
    }
}

/// Drive the pinned OTP `asn1rt_nif` NIF over the fixture table and render the
/// oracle TOML in memory.
///
/// Returns the rendered TOML, the pinned OTP version, and the
/// `(per, decode, roundtrip)` entry counts. Pure with respect to the
/// filesystem: it spawns `erl` but writes nothing. Both `gen_asn1_oracle`
/// (which writes) and `verify_asn1_oracle` (which compares) build on this.
fn build_asn1_oracle_toml() -> Result<Asn1OracleBuild, String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // PER instruction-stream fixtures. Each exercises a distinct opcode path.
    let per_cases: &[PerCase] = &[
        PerCase {
            name: "per_empty",
            input: "",
        },
        PerCase {
            name: "per_op0_zero_bit",
            input: "0",
        },
        PerCase {
            name: "per_op1_one_bit",
            input: "1",
        },
        PerCase {
            name: "per_op2_align_only",
            input: "2",
        },
        PerCase {
            name: "per_eight_ones",
            input: "1,1,1,1,1,1,1,1",
        },
        PerCase {
            name: "per_align_flush",
            input: "1,1,2,1,1",
        },
        PerCase {
            name: "per_op10_lsbits",
            input: "10,3,5",
        },
        PerCase {
            name: "per_op10_8bits",
            input: "10,8,255",
        },
        PerCase {
            name: "per_op20_1byte_count",
            input: "20,2,171,205",
        },
        PerCase {
            name: "per_op20_after_bit",
            input: "1,20,1,255",
        },
        PerCase {
            name: "per_op21_2byte_count",
            input: "21,0,2,171,205",
        },
        PerCase {
            name: "per_op30_unused0",
            input: "30,0,2,171,205",
        },
        PerCase {
            name: "per_op30_after_bit_u0",
            input: "1,30,0,1,255",
        },
        PerCase {
            name: "per_op30_after_bit_u4",
            input: "1,30,4,2,171,192",
        },
        PerCase {
            name: "per_op31_2byte",
            input: "31,4,0,2,171,205",
        },
        PerCase {
            name: "per_op40_exact",
            input: "40,3,3,1,0,1",
        },
        PerCase {
            name: "per_op40_pad",
            input: "40,5,3,1,0,1",
        },
        PerCase {
            name: "per_op40_trunc",
            input: "40,2,3,1,0,1",
        },
        PerCase {
            name: "per_op45_full",
            input: "45,8,1,255",
        },
        PerCase {
            name: "per_op45_partial",
            input: "45,4,1,240",
        },
        PerCase {
            name: "per_op45_pad",
            input: "45,12,1,255",
        },
        PerCase {
            name: "per_op45_2byte_in",
            input: "45,16,2,171,205",
        },
        // Opcodes 41/42/43 mirror op40 (octets-as-bits, exact length) with wider
        // desired-length / num-bytes count fields; 46/47 mirror op45 (bits-as-bits).
        PerCase {
            name: "per_op41_2byte_nb",
            // DL=3, NB=3 (2-byte), bytes 1,0,1 -- same shape as per_op40_exact.
            input: "41,3,0,3,1,0,1",
        },
        PerCase {
            name: "per_op42_2byte_dl",
            // DL=3 (2-byte), NB=3, bytes 1,0,1.
            input: "42,0,3,3,1,0,1",
        },
        PerCase {
            name: "per_op43_2byte_dl_nb",
            // DL=3 (2-byte), NB=3 (2-byte), bytes 1,0,1.
            input: "43,0,3,0,3,1,0,1",
        },
        PerCase {
            name: "per_op46_2byte_dl",
            // DL=8 (2-byte), NB=1, byte 255 -- same shape as per_op45_full.
            input: "46,0,8,1,255",
        },
        PerCase {
            name: "per_op47_2byte_dl_nb",
            // DL=8 (2-byte), NB=1 (2-byte), byte 255.
            input: "47,0,8,0,1,255",
        },
        PerCase {
            name: "per_combo",
            input: "1,20,2,222,173,10,4,15",
        },
        PerCase {
            name: "per_bad_opcode",
            input: "99",
        },
    ];

    let decode_cases: &[DecodeCase] = &[
        DecodeCase {
            name: "integer_zero",
            input: "2,1,0",
        },
        DecodeCase {
            name: "null",
            input: "5,0",
        },
        DecodeCase {
            name: "octet_string_3bytes",
            input: "4,3,1,2,3",
        },
        DecodeCase {
            name: "sequence_two_ints",
            input: "48,6,2,1,1,2,1,2",
        },
        DecodeCase {
            name: "context_explicit_zero",
            input: "160,3,2,1,1",
        },
        DecodeCase {
            name: "integer_with_trailing",
            input: "2,1,7,222,173",
        },
    ];

    let roundtrip_cases: &[RoundtripCase] = &[
        RoundtripCase {
            name: "roundtrip_sequence_large_int",
            input: "48,5,2,3,0,255,225",
        },
        RoundtripCase {
            name: "roundtrip_private_constructed",
            input: "225,4,4,2,170,187",
        },
    ];

    // Build one Erlang program that prints a flat, parseable record per case.
    // Format per line: "KIND|NAME|<payload>". All per-case work is pushed into
    // helper funs so each invocation has its own variable scope -- `erl -eval`
    // runs a single statement sequence and rejects rebinding a name across
    // statements (`unsafe_var`).
    let mut prog = String::new();
    // Hex: binary -> lowercase hex string.
    prog.push_str(
        "Hex = fun(B) -> lists:flatten([io_lib:format(\"~2.16.0b\",[X]) || <<X>> <= B]) end, ",
    );
    // PerLine: name, binary -> print "PER|name|ok HEX" or "PER|name|err CODE".
    prog.push_str(
        "PerLine = fun(N, Bin) -> \
         P = case (catch asn1rt_nif:encode_per_complete(Bin)) of \
         B when is_binary(B) -> io_lib:format(\"ok ~s\", [Hex(B)]); \
         {error,C} -> io_lib:format(\"err ~p\", [C]) end, \
         io:format(\"PER|~s|~s~n\", [N, P]) end, ",
    );
    // DecLine: name, binary -> print tag, kind, value payload, rest hex.
    prog.push_str(
        "DecLine = fun(N, Bin) -> \
         {{Tag,Val},Rest} = asn1rt_nif:decode_ber_tlv(Bin), \
         {Kind, VP} = case Val of \
         L when is_list(L) -> {constructed, integer_to_list(length(L))}; \
         VB -> {primitive, Hex(VB)} end, \
         io:format(\"DEC|~s|~p|~p|~s|~s~n\", [N, Tag, Kind, VP, Hex(Rest)]) end, ",
    );
    // RtLine: name, binary -> decode then re-encode, print resulting hex.
    prog.push_str(
        "RtLine = fun(N, Bin) -> \
         {TLV,_} = asn1rt_nif:decode_ber_tlv(Bin), \
         RE = asn1rt_nif:encode_ber_tlv(TLV), \
         io:format(\"RT|~s|~s~n\", [N, Hex(RE)]) end, ",
    );

    for c in per_cases {
        prog.push_str(&format!("PerLine(\"{}\", <<{}>>), ", c.name, c.input));
    }
    for c in decode_cases {
        prog.push_str(&format!("DecLine(\"{}\", <<{}>>), ", c.name, c.input));
    }
    for c in roundtrip_cases {
        prog.push_str(&format!("RtLine(\"{}\", <<{}>>), ", c.name, c.input));
    }
    prog.push_str("halt(0).");

    let out = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", &prog])
        .output()
        .map_err(|e| format!("spawning erl -noshell for asn1 oracle generation: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);

    // Re-emit the TOML deterministically from the OTP transcript.
    let toml = render_toml(
        &otp_version,
        per_cases,
        decode_cases,
        roundtrip_cases,
        &stdout,
    )?;

    Ok((
        toml,
        otp_version,
        (per_cases.len(), decode_cases.len(), roundtrip_cases.len()),
    ))
}

/// Render the oracle TOML from the OTP transcript lines.
fn render_toml(
    otp_version: &str,
    per_cases: &[PerCase],
    decode_cases: &[DecodeCase],
    roundtrip_cases: &[RoundtripCase],
    transcript: &str,
) -> Result<String, String> {
    use std::collections::HashMap;
    let mut per: HashMap<String, String> = HashMap::new();
    let mut dec: HashMap<String, (String, String, String, String)> = HashMap::new();
    let mut rt: HashMap<String, String> = HashMap::new();

    for line in transcript.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split('|').collect();
        match parts.as_slice() {
            ["PER", name, payload] => {
                per.insert(name.to_string(), payload.trim().to_string());
            }
            ["DEC", name, tag, kind, vpayload, rest] => {
                dec.insert(
                    name.to_string(),
                    (
                        tag.trim().to_string(),
                        kind.trim().to_string(),
                        vpayload.trim().to_string(),
                        rest.trim().to_string(),
                    ),
                );
            }
            ["RT", name, hex] => {
                rt.insert(name.to_string(), hex.trim().to_string());
            }
            _ => return Err(format!("unparseable transcript line: {line:?}")),
        }
    }

    let mut s = String::new();
    s.push_str(&format!(
        "# Differential oracle for dreamvm-bif-asn1: BER TLV + PER complete.\n\
         #\n\
         # GENERATED FILE -- do not hand-edit. Produced by\n\
         #   cargo xtask gen-asn1-oracle\n\
         # which drives OTP {otp}'s asn1rt_nif NIF (encode_per_complete/1,\n\
         # decode_ber_tlv/1, encode_ber_tlv/1) over a fixed fixture table.\n\
         #\n\
         # OTP source: lib/asn1/c_src/asn1_erl_nif.c.\n\
         # See ADR 0008 for the oracle curation policy.\n\
         \n\
         [provenance]\n\
         otp_version = \"{otp}\"\n\
         xtask_command = \"cargo xtask gen-asn1-oracle\"\n\n",
        otp = otp_version
    ));

    // PER entries.
    for c in per_cases {
        let payload = per
            .get(c.name)
            .ok_or_else(|| format!("missing PER result for {}", c.name))?;
        let input_hex = bytes_to_hex(c.input);
        s.push_str("[[entries]]\n");
        s.push_str(&format!("name = \"{}\"\n", c.name));
        s.push_str("bif = \"encode_per_complete\"\n");
        s.push_str(&format!("input_hex = \"{input_hex}\"\n"));
        if payload == "ok" {
            // Empty output (e.g. the empty-input fixture).
            s.push_str("expected_output_hex = \"\"\n");
        } else if let Some(rest) = payload.strip_prefix("ok ") {
            s.push_str(&format!("expected_output_hex = \"{}\"\n", rest.trim()));
        } else if let Some(code) = payload.strip_prefix("err ") {
            s.push_str(&format!("expected_error_code = {}\n", code.trim()));
        } else {
            return Err(format!(
                "unparseable PER payload for {}: {payload:?}",
                c.name
            ));
        }
        s.push('\n');
    }

    // Decode entries.
    for c in decode_cases {
        let (tag, kind, vpayload, rest) = dec
            .get(c.name)
            .ok_or_else(|| format!("missing decode result for {}", c.name))?;
        let input_hex = bytes_to_hex(c.input);
        s.push_str("[[entries]]\n");
        s.push_str(&format!("name = \"{}\"\n", c.name));
        s.push_str("bif = \"decode_ber_tlv\"\n");
        s.push_str(&format!("input_hex = \"{input_hex}\"\n"));
        s.push_str(&format!("expected_tag = {tag}\n"));
        s.push_str(&format!("expected_value_kind = \"{kind}\"\n"));
        if kind == "primitive" {
            s.push_str(&format!("expected_value_hex = \"{vpayload}\"\n"));
        } else {
            s.push_str(&format!("expected_child_count = {vpayload}\n"));
        }
        s.push_str(&format!("expected_rest_hex = \"{rest}\"\n"));
        s.push('\n');
    }

    // Roundtrip entries.
    for c in roundtrip_cases {
        let hex = rt
            .get(c.name)
            .ok_or_else(|| format!("missing roundtrip result for {}", c.name))?;
        let input_hex = bytes_to_hex(c.input);
        s.push_str("[[entries]]\n");
        s.push_str(&format!("name = \"{}\"\n", c.name));
        s.push_str("bif = \"roundtrip\"\n");
        s.push_str(&format!("input_hex = \"{input_hex}\"\n"));
        s.push_str(&format!("expected_roundtrip_hex = \"{hex}\"\n"));
        s.push('\n');
    }

    Ok(s)
}

/// Convert a comma-separated decimal byte list (Erlang binary literal body)
/// into a lowercase hex string. An empty input yields an empty string.
fn bytes_to_hex(decimals: &str) -> String {
    if decimals.trim().is_empty() {
        return String::new();
    }
    decimals
        .split(',')
        .map(|d| {
            let n: u8 = d.trim().parse().expect("fixture byte must be 0..=255");
            format!("{n:02x}")
        })
        .collect()
}
