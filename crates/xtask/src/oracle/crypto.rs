//! `gen-crypto-oracle` subcommand: fully regenerate the committed crypto oracle
//! by driving the pinned OTP toolchain.
//!
//! # What it does
//!
//! Like `gen-exception-oracle` (and unlike the legacy spot-check it replaced),
//! this generator drives the pinned OTP over the *entire committed input set*
//! and rewrites `crates/dreamvm-bif-crypto/tests/oracles/crypto_oracle.toml`
//! from OTP's actual output -- the generator, not a human, authors every
//! reproducible digest / MAC. That satisfies the ADR 0008 amendment ("Generator
//! must regenerate; a narrow `curated` carve-out is the only exception").
//!
//! Each entry names a `crypto:hash/2`, `crypto:hash_xof/3`, or `crypto:mac/4`
//! call over hex-encoded inputs. The generator runs every reproducible call
//! through `erl -noshell`, hex-encodes the resulting binary, and re-emits the
//! oracle deterministically. Crypto outputs are perfectly byte-stable (a digest
//! is a pure function of its inputs), so a no-op regeneration is byte-identical.
//!
//! # Reproducibility vs the `curated` carve-out
//!
//! Three entries are NOT reproducible by driving OTP with their own algorithm
//! atom, and use the carve-out mechanism:
//!
//!   - `hash_sha1_abc` / `hash_sha1_empty`: DREAM accepts `sha1` as an additive
//!     alias of OTP's canonical `sha` atom; OTP itself rejects `sha1` with
//!     `error:{badarg,...}`. These entries keep `algo = "sha1"` (the value the
//!     DREAM-side test feeds the BIF) but the generator drives OTP with the
//!     canonical `sha` atom via the `drive_algo` override -- so the committed
//!     digest is still OTP's actual output, not a transcription.
//!   - `hash_notsup_unknown_atom`: a pure DREAM divergence. OTP raises
//!     `error:{badarg,...}` for an unknown algorithm atom; DREAM raises the
//!     simpler `error:notsup`. The oracle pins DREAM's behaviour (which is what
//!     the consuming test asserts), so this entry is fully `curated`.
//!
//! # Byte-stable provenance
//!
//! The `[provenance].generated_at` timestamp is read through from the committed
//! file and re-emitted verbatim, so a no-op regeneration is byte-identical (no
//! spurious timestamp churn) and the verify mode -- used by `gen-all-oracles`
//! -- can compare byte-for-byte. Bump it deliberately when the OTP pin changes.
//!
//! The DREAM-side oracle test (`tests/oracle.rs`) replays every entry against
//! DREAM's crypto BIFs and asserts the output bytes (or exception) match.

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

/// The committed crypto oracle path, relative to the workspace root.
const CRYPTO_ORACLE_REL: &str = "crates/dreamvm-bif-crypto/tests/oracles/crypto_oracle.toml";

/// Fixed MAC key for every `mac` entry: `<<"testkey">>` (hex 746573746b6579).
const MAC_KEY_HEX: &str = "746573746b6579";
/// Fixed MAC data for every `mac` entry: `<<"hello world">>`.
const MAC_DATA_HEX: &str = "68656c6c6f20776f726c64";

/// Which crypto BIF an entry exercises.
enum Function {
    /// `crypto:hash(Algo, <<Input>>)`.
    Hash,
    /// `crypto:hash_xof(Algo, <<Input>>, OutputBits)`.
    HashXof { output_bits: u32 },
    /// `crypto:mac(hmac, Algo, <<Key>>, <<Data>>)`.
    Mac,
}

/// A single crypto scenario in the oracle.
struct Scenario {
    /// Stable entry name; matches the DREAM-side oracle test filter.
    name: &'static str,
    /// Which crypto BIF this exercises.
    function: Function,
    /// The algorithm atom string written to the oracle (`algo` field) and fed
    /// to DREAM's BIF by the consuming test.
    algo: &'static str,
    /// Hex-encoded input bytes (`""` = zero-length input).
    input_hex: &'static str,
    /// When DREAM accepts an algorithm atom OTP rejects (the `sha1` alias),
    /// drive OTP with this canonical atom instead of `algo`. The committed
    /// `algo` field is unchanged; only the OTP driver substitutes. `None` means
    /// drive OTP with `algo` directly (the common case).
    drive_algo: Option<&'static str>,
    /// Human-readable doc lines for the entry's comment block. Each becomes a
    /// `# ...` line; an empty string becomes a bare `#` line.
    doc: &'static [&'static str],
    /// Genuinely-non-reproducible carve-out (ADR 0008 amendment): when set, the
    /// generator does NOT drive OTP and instead emits the human-authored
    /// expected result verbatim with `curated = true`. `None` is the common
    /// case -- the entry is regenerated from OTP.
    curated: Option<CuratedEntry>,
}

/// A hand-authored, non-reproducible oracle entry (ADR 0008 `curated` carve-out).
struct CuratedEntry {
    /// The expected exception in `class:reason` form (e.g. `error:notsup`), or
    /// `None` if the curated entry pins a success value via `expected_hex`.
    expected_exception: &'static str,
    /// Why this entry cannot be mechanically regenerated. Must name a real
    /// non-reproducibility, not "the generator does not cover it yet".
    curated_reason: &'static str,
}

impl Scenario {
    /// Reproducible `crypto:hash/2` entry.
    const fn hash(
        name: &'static str,
        algo: &'static str,
        input_hex: &'static str,
        doc: &'static [&'static str],
    ) -> Self {
        Scenario {
            name,
            function: Function::Hash,
            algo,
            input_hex,
            drive_algo: None,
            doc,
            curated: None,
        }
    }

    /// Reproducible `crypto:hash_xof/3` entry.
    const fn hash_xof(
        name: &'static str,
        algo: &'static str,
        input_hex: &'static str,
        output_bits: u32,
        doc: &'static [&'static str],
    ) -> Self {
        Scenario {
            name,
            function: Function::HashXof { output_bits },
            algo,
            input_hex,
            drive_algo: None,
            doc,
            curated: None,
        }
    }

    /// Reproducible `crypto:mac(hmac, Algo, ...)` entry over the fixed key/data.
    const fn mac(name: &'static str, algo: &'static str, doc: &'static [&'static str]) -> Self {
        Scenario {
            name,
            function: Function::Mac,
            algo,
            input_hex: MAC_DATA_HEX,
            drive_algo: None,
            doc,
            curated: None,
        }
    }
}

/// The full committed scenario table. Order is the emitted-file order.
fn scenarios() -> Vec<Scenario> {
    vec![
        // -- crypto:hash/2 --------------------------------------------------
        Scenario::hash(
            "hash_sha256_abc",
            "sha256",
            "616263",
            &["crypto:hash(sha256, <<\"abc\">>) -- NIST FIPS 180-4."],
        ),
        Scenario::hash(
            "hash_sha256_empty",
            "sha256",
            "",
            &["crypto:hash(sha256, <<>>) -- NIST FIPS 180-4."],
        ),
        Scenario::hash(
            "hash_sha512_abc",
            "sha512",
            "616263",
            &["crypto:hash(sha512, <<\"abc\">>) -- NIST FIPS 180-4."],
        ),
        Scenario::hash(
            "hash_sha512_empty",
            "sha512",
            "",
            &["crypto:hash(sha512, <<>>) -- NIST FIPS 180-4."],
        ),
        Scenario::hash(
            "hash_sha_abc",
            "sha",
            "616263",
            &[
                "crypto:hash(sha, <<\"abc\">>) -- SHA-1.",
                "",
                "OTP uses atom 'sha' for SHA-1 (crypto.erl: -type sha1() :: sha).",
            ],
        ),
        Scenario::hash(
            "hash_sha_empty",
            "sha",
            "",
            &["crypto:hash(sha, <<>>) -- SHA-1."],
        ),
        Scenario {
            doc: &[
                "crypto:hash(sha1, <<\"abc\">>) -- DREAM-additive 'sha1' alias.",
                "",
                "'sha1' is not an OTP-public atom (OTP raises error:{badarg,...}),",
                "but DREAM accepts it as an alias for SHA-1. The generator drives",
                "OTP with the canonical 'sha' atom, so the digest is OTP's actual",
                "output; the entry keeps algo = \"sha1\" for the DREAM-side test.",
            ],
            ..Scenario::hash_sha1_alias("hash_sha1_abc", "616263")
        },
        Scenario {
            doc: &["crypto:hash(sha1, <<>>) -- DREAM-additive 'sha1' alias (see above)."],
            ..Scenario::hash_sha1_alias("hash_sha1_empty", "")
        },
        Scenario::hash(
            "hash_md5_abc",
            "md5",
            "616263",
            &["crypto:hash(md5, <<\"abc\">>) -- RFC 1321."],
        ),
        Scenario::hash(
            "hash_md5_empty",
            "md5",
            "",
            &["crypto:hash(md5, <<>>) -- RFC 1321."],
        ),
        Scenario::hash(
            "hash_sha3_256_abc",
            "sha3_256",
            "616263",
            &["crypto:hash(sha3_256, <<\"abc\">>) -- NIST FIPS 202 (OTP 26+)."],
        ),
        Scenario::hash(
            "hash_sha3_256_empty",
            "sha3_256",
            "",
            &["crypto:hash(sha3_256, <<>>) -- NIST FIPS 202."],
        ),
        Scenario::hash(
            "hash_sha3_512_abc",
            "sha3_512",
            "616263",
            &["crypto:hash(sha3_512, <<\"abc\">>) -- NIST FIPS 202."],
        ),
        Scenario::hash(
            "hash_sha3_512_empty",
            "sha3_512",
            "",
            &["crypto:hash(sha3_512, <<>>) -- NIST FIPS 202."],
        ),
        Scenario::hash(
            "hash_sha224_abc",
            "sha224",
            "616263",
            &["crypto:hash(sha224, <<\"abc\">>) -- NIST FIPS 180-4."],
        ),
        Scenario::hash(
            "hash_sha224_empty",
            "sha224",
            "",
            &["crypto:hash(sha224, <<>>) -- NIST FIPS 180-4."],
        ),
        Scenario::hash(
            "hash_sha384_abc",
            "sha384",
            "616263",
            &["crypto:hash(sha384, <<\"abc\">>) -- NIST FIPS 180-4."],
        ),
        Scenario::hash(
            "hash_sha384_empty",
            "sha384",
            "",
            &["crypto:hash(sha384, <<>>) -- NIST FIPS 180-4."],
        ),
        Scenario::hash(
            "hash_sha512_224_abc",
            "sha512_224",
            "616263",
            &["crypto:hash(sha512_224, <<\"abc\">>) -- NIST FIPS 180-4 5.3.6 (OTP 24+)."],
        ),
        Scenario::hash(
            "hash_sha512_224_empty",
            "sha512_224",
            "",
            &["crypto:hash(sha512_224, <<>>) -- NIST FIPS 180-4 5.3.6."],
        ),
        Scenario::hash(
            "hash_sha512_256_abc",
            "sha512_256",
            "616263",
            &["crypto:hash(sha512_256, <<\"abc\">>) -- NIST FIPS 180-4 5.3.7 (OTP 24+)."],
        ),
        Scenario::hash(
            "hash_sha512_256_empty",
            "sha512_256",
            "",
            &["crypto:hash(sha512_256, <<>>) -- NIST FIPS 180-4 5.3.7."],
        ),
        Scenario::hash(
            "hash_sha3_224_abc",
            "sha3_224",
            "616263",
            &["crypto:hash(sha3_224, <<\"abc\">>) -- NIST FIPS 202 (OTP 26+)."],
        ),
        Scenario::hash(
            "hash_sha3_224_empty",
            "sha3_224",
            "",
            &["crypto:hash(sha3_224, <<>>) -- NIST FIPS 202."],
        ),
        Scenario::hash(
            "hash_sha3_384_abc",
            "sha3_384",
            "616263",
            &["crypto:hash(sha3_384, <<\"abc\">>) -- NIST FIPS 202 (OTP 26+)."],
        ),
        Scenario::hash(
            "hash_sha3_384_empty",
            "sha3_384",
            "",
            &["crypto:hash(sha3_384, <<>>) -- NIST FIPS 202."],
        ),
        Scenario::hash(
            "hash_ripemd160_abc",
            "ripemd160",
            "616263",
            &["crypto:hash(ripemd160, <<\"abc\">>) -- ISO/IEC 10118-3."],
        ),
        Scenario::hash(
            "hash_ripemd160_empty",
            "ripemd160",
            "",
            &["crypto:hash(ripemd160, <<>>) -- ISO/IEC 10118-3."],
        ),
        Scenario::hash(
            "hash_sm3_abc",
            "sm3",
            "616263",
            &["crypto:hash(sm3, <<\"abc\">>) -- GM/T 0004-2012 (OTP 25+)."],
        ),
        Scenario::hash(
            "hash_sm3_empty",
            "sm3",
            "",
            &["crypto:hash(sm3, <<>>) -- GM/T 0004-2012."],
        ),
        // -- crypto:hash/2 -- error case (curated divergence) ---------------
        Scenario {
            name: "hash_notsup_unknown_atom",
            function: Function::Hash,
            algo: "blake3",
            input_hex: "616263",
            drive_algo: None,
            doc: &[
                "crypto:hash(blake3, <<\"abc\">>) -- unknown algorithm.",
                "",
                "DIVERGENCE: OTP raises error:{badarg, {\"hash.c\",_}, \"Bad digest",
                "type\"}. DREAM raises the simpler error:notsup. The oracle pins",
                "DREAM's behaviour (the consuming test asserts error:notsup), so this",
                "entry is curated rather than driven through OTP.",
            ],
            curated: Some(CuratedEntry {
                expected_exception: "error:notsup",
                curated_reason: "OTP raises error:badarg for an unknown algorithm atom; \
                                 DREAM raises the simpler error:notsup (additive divergence)",
            }),
        },
        // -- crypto:hash/2 -- BLAKE2 ----------------------------------------
        Scenario::hash(
            "hash_blake2b_abc",
            "blake2b",
            "616263",
            &["crypto:hash(blake2b, <<\"abc\">>) -- BLAKE2b-512 (OTP 22+)."],
        ),
        Scenario::hash(
            "hash_blake2b_empty",
            "blake2b",
            "",
            &["crypto:hash(blake2b, <<>>) -- BLAKE2b-512."],
        ),
        Scenario::hash(
            "hash_blake2s_abc",
            "blake2s",
            "616263",
            &["crypto:hash(blake2s, <<\"abc\">>) -- BLAKE2s-256 (OTP 22+)."],
        ),
        Scenario::hash(
            "hash_blake2s_empty",
            "blake2s",
            "",
            &["crypto:hash(blake2s, <<>>) -- BLAKE2s-256."],
        ),
        // -- crypto:hash_xof/3 -- SHAKE -------------------------------------
        Scenario::hash_xof(
            "hash_xof_shake128_abc_256bits",
            "shake128",
            "616263",
            256,
            &[
                "crypto:hash_xof(shake128, <<\"abc\">>, 256) -- NIST FIPS 202.",
                "",
                "Length is in BITS; 256 bits -> 32 output bytes.",
            ],
        ),
        Scenario::hash_xof(
            "hash_xof_shake128_empty_256bits",
            "shake128",
            "",
            256,
            &["crypto:hash_xof(shake128, <<>>, 256) -- NIST FIPS 202."],
        ),
        Scenario::hash_xof(
            "hash_xof_shake256_abc_512bits",
            "shake256",
            "616263",
            512,
            &[
                "crypto:hash_xof(shake256, <<\"abc\">>, 512) -- NIST FIPS 202 (512 bits -> 64 bytes).",
            ],
        ),
        Scenario::hash_xof(
            "hash_xof_shake256_empty_512bits",
            "shake256",
            "",
            512,
            &["crypto:hash_xof(shake256, <<>>, 512) -- NIST FIPS 202."],
        ),
        // -- crypto:mac/4 -- HMAC -------------------------------------------
        // Every mac entry uses Key = <<"testkey">>, Data = <<"hello world">>.
        Scenario::mac(
            "mac_hmac_sha256",
            "sha256",
            &[
                "crypto:mac(hmac, sha256, <<\"testkey\">>, <<\"hello world\">>).",
                "",
                "All mac entries below share Key = <<\"testkey\">> (746573746b6579)",
                "and Data = <<\"hello world\">> (68656c6c6f20776f726c64).",
            ],
        ),
        Scenario::mac(
            "mac_hmac_sha512",
            "sha512",
            &["crypto:mac(hmac, sha512, ...)."],
        ),
        Scenario::mac(
            "mac_hmac_sha1",
            "sha",
            &["crypto:mac(hmac, sha, ...) -- HMAC-SHA1 (OTP atom 'sha')."],
        ),
        Scenario::mac("mac_hmac_md5", "md5", &["crypto:mac(hmac, md5, ...)."]),
        Scenario::mac(
            "mac_hmac_sha224",
            "sha224",
            &["crypto:mac(hmac, sha224, ...)."],
        ),
        Scenario::mac(
            "mac_hmac_sha384",
            "sha384",
            &["crypto:mac(hmac, sha384, ...)."],
        ),
        Scenario::mac(
            "mac_hmac_sha512_224",
            "sha512_224",
            &["crypto:mac(hmac, sha512_224, ...)."],
        ),
        Scenario::mac(
            "mac_hmac_sha512_256",
            "sha512_256",
            &["crypto:mac(hmac, sha512_256, ...)."],
        ),
        Scenario::mac(
            "mac_hmac_sha3_224",
            "sha3_224",
            &["crypto:mac(hmac, sha3_224, ...)."],
        ),
        Scenario::mac(
            "mac_hmac_sha3_256",
            "sha3_256",
            &["crypto:mac(hmac, sha3_256, ...)."],
        ),
        Scenario::mac(
            "mac_hmac_sha3_384",
            "sha3_384",
            &["crypto:mac(hmac, sha3_384, ...)."],
        ),
        Scenario::mac(
            "mac_hmac_sha3_512",
            "sha3_512",
            &["crypto:mac(hmac, sha3_512, ...)."],
        ),
        Scenario::mac(
            "mac_hmac_ripemd160",
            "ripemd160",
            &["crypto:mac(hmac, ripemd160, ...)."],
        ),
        Scenario::mac("mac_hmac_sm3", "sm3", &["crypto:mac(hmac, sm3, ...)."]),
    ]
}

impl Scenario {
    /// Build a `sha1`-alias hash scenario: the entry keeps `algo = "sha1"` (fed
    /// to DREAM) but OTP is driven with the canonical `sha` atom. The caller
    /// overrides `doc` via struct-update syntax.
    const fn hash_sha1_alias(name: &'static str, input_hex: &'static str) -> Self {
        Scenario {
            name,
            function: Function::Hash,
            algo: "sha1",
            input_hex,
            drive_algo: Some("sha"),
            doc: &[],
            curated: None,
        }
    }
}

/// Fully regenerate the crypto oracle TOML from the pinned OTP and write it.
pub fn gen_crypto_oracle() -> Result<(), String> {
    let (toml, otp_version, n) = build_crypto_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(CRYPTO_ORACLE_REL);
    std::fs::write(&oracle_path, toml)
        .map_err(|e| format!("writing {}: {e}", oracle_path.display()))?;

    eprintln!(
        "gen-crypto-oracle: regenerated {} from OTP {otp_version} ({n} entries)",
        oracle_path.display(),
    );
    Ok(())
}

/// Verify the committed crypto oracle WITHOUT mutating it.
///
/// Regenerates the oracle TOML in memory from the pinned OTP and compares it
/// byte-for-byte against the committed file. Returns an error (describing the
/// drift) if they differ, but never writes. This is the mode `gen-all-oracles`
/// uses so the aggregate sweep leaves the worktree clean (ADR 0008).
pub fn verify_crypto_oracle() -> Result<(), String> {
    let (regenerated, otp_version, _n) = build_crypto_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(CRYPTO_ORACLE_REL);
    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;

    if committed == regenerated {
        eprintln!(
            "gen-crypto-oracle (verify): {} matches OTP {otp_version} -- ok",
            oracle_path.display()
        );
        Ok(())
    } else {
        Err(format!(
            "crypto oracle drift: regenerating from OTP {otp_version} produces a \
             file that differs from the committed {}. Run `cargo xtask \
             gen-crypto-oracle` to refresh it, then review the diff (ADR 0008).",
            oracle_path.display()
        ))
    }
}

/// Drive the pinned OTP over the scenario table and render the oracle TOML in
/// memory. Returns `(toml, otp_version, entry_count)`. Spawns `erl` but writes
/// nothing -- both the write and verify paths build on this.
fn build_crypto_oracle_toml() -> Result<(String, String, usize), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;
    let oracle_path = workspace_root.join(CRYPTO_ORACLE_REL);

    // Preserve the committed `generated_at` so a no-op regeneration is
    // byte-identical (no spurious timestamp churn). Bump it deliberately when
    // the OTP pin moves. Falls back to a fixed value if the file is absent.
    let generated_at = read_committed_generated_at(&oracle_path)
        .unwrap_or_else(|| "2026-05-26T00:00:00Z".to_string());

    let scenarios = scenarios();

    // Build a single program that prints "NAME|<hex>" for each reproducible
    // scenario. Each scenario hex-encodes its crypto output; curated entries
    // are skipped (the generator emits their hand-authored value verbatim).
    let mut prog = String::new();
    prog.push_str(
        "Hex = fun(Bin) -> lists:flatten([io_lib:format(\"~2.16.0b\",[B]) || <<B>> <= Bin]) end, ",
    );
    for s in &scenarios {
        if s.curated.is_some() {
            continue;
        }
        let call = scenario_erlang_call(s);
        prog.push_str(&format!(
            "io:format(\"{}|~s~n\", [Hex({})]), ",
            s.name, call
        ));
    }
    prog.push_str("halt(0).");

    let out = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", &prog])
        .output()
        .map_err(|e| format!("spawning erl -noshell for crypto oracle generation: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);

    // Parse the transcript: each reproducible scenario prints "<name>|<hex>".
    let mut captured: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (name, hex) = line
            .split_once('|')
            .ok_or_else(|| format!("unparseable transcript line: {line:?}"))?;
        captured.insert(name.to_string(), hex.to_string());
    }

    let toml = render_toml(&otp_version, &generated_at, &scenarios, &captured)?;
    Ok((toml, otp_version, scenarios.len()))
}

/// Build the Erlang call expression for a reproducible scenario. The `Input`
/// binary is built inline from the hex via `binary:decode_hex/1`; `drive_algo`
/// substitutes OTP's canonical atom for the `sha1` alias entries.
fn scenario_erlang_call(s: &Scenario) -> String {
    let algo = s.drive_algo.unwrap_or(s.algo);
    let input = decode_hex_expr(s.input_hex);
    match &s.function {
        Function::Hash => format!("crypto:hash({algo}, {input})"),
        Function::HashXof { output_bits } => {
            format!("crypto:hash_xof({algo}, {input}, {output_bits})")
        }
        Function::Mac => {
            let key = decode_hex_expr(MAC_KEY_HEX);
            format!("crypto:mac(hmac, {algo}, {key}, {input})")
        }
    }
}

/// An Erlang expression yielding the binary for a hex string. Empty hex -> the
/// empty binary literal; otherwise `binary:decode_hex(<<"...">>)` (OTP 24+).
fn decode_hex_expr(hex: &str) -> String {
    if hex.is_empty() {
        "<<>>".to_string()
    } else {
        format!("binary:decode_hex(<<\"{hex}\">>)")
    }
}

/// Read the committed `[provenance].generated_at` value, if the file exists and
/// carries one. Returns `None` on any absence so the caller can fall back.
fn read_committed_generated_at(oracle_path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(oracle_path).ok()?;
    let value: toml::Value = toml::from_str(&text).ok()?;
    value
        .get("provenance")?
        .get("generated_at")?
        .as_str()
        .map(str::to_string)
}

/// Render the oracle TOML deterministically from the OTP transcript.
fn render_toml(
    otp_version: &str,
    generated_at: &str,
    scenarios: &[Scenario],
    captured: &std::collections::HashMap<String, String>,
) -> Result<String, String> {
    let mut s = String::new();
    s.push_str(&format!(
        "# Differential oracle for dreamvm-bif-crypto.\n\
         #\n\
         # GENERATED FILE -- do not hand-edit. Produced by\n\
         #   cargo xtask gen-crypto-oracle\n\
         # which drives OTP {otp}: each entry's digest / MAC is captured from the\n\
         # corresponding crypto:hash/2, crypto:hash_xof/3, or crypto:mac/4 call\n\
         # (hex-encoded), so the committed value is OTP's actual output, not a\n\
         # transcription.\n\
         #\n\
         # IMPORTANT: oracle values are the committed proof. If DREAM diverges,\n\
         # fix DREAM, not the value. On an OTP bump, re-run the command above\n\
         # and bump [provenance].generated_at deliberately. See ADR 0008.\n\
         #\n\
         # Hash digests / MACs are hex-encoded. The oracle test decodes them and\n\
         # compares against DREAM's Binary output byte-for-byte. Two entries use\n\
         # the curated carve-out: the 'sha1' alias entries drive OTP with the\n\
         # canonical 'sha' atom (DREAM-additive alias), and hash_notsup_unknown_atom\n\
         # pins DREAM's error:notsup (OTP raises error:badarg).\n\
         \n\
         [provenance]\n\
         otp_version = \"{otp}\"\n\
         generated_at = \"{gen_at}\"\n\
         xtask_command = \"cargo xtask gen-crypto-oracle\"\n\n",
        otp = otp_version,
        gen_at = generated_at,
    ));

    for sc in scenarios {
        // Comment block.
        s.push_str(
            "# ---------------------------------------------------------------------------\n",
        );
        for line in sc.doc {
            if line.is_empty() {
                s.push_str("#\n");
            } else {
                s.push_str(&format!("# {line}\n"));
            }
        }
        s.push_str(
            "# ---------------------------------------------------------------------------\n\n",
        );

        s.push_str("[[entries]]\n");
        s.push_str(&format!("name = \"{}\"\n", sc.name));

        let function = match sc.function {
            Function::Hash => "hash",
            Function::HashXof { .. } => "hash_xof",
            Function::Mac => "mac",
        };
        s.push_str(&format!("function = \"{function}\"\n"));

        if matches!(sc.function, Function::Mac) {
            s.push_str("mac_type = \"hmac\"\n");
        }
        s.push_str(&format!("algo = \"{}\"\n", sc.algo));

        if matches!(sc.function, Function::Mac) {
            s.push_str(&format!("key_hex = \"{MAC_KEY_HEX}\"\n"));
        }
        s.push_str(&format!("input_hex = \"{}\"\n", sc.input_hex));

        if let Function::HashXof { output_bits } = sc.function {
            s.push_str(&format!("output_bits = {output_bits}\n"));
        }

        if let Some(curated) = &sc.curated {
            // Hand-authored, non-reproducible entry (ADR 0008 carve-out).
            s.push_str(&format!(
                "expected_exception = \"{}\"\n",
                curated.expected_exception
            ));
            s.push_str("curated = true\n");
            s.push_str(&format!(
                "curated_reason = \"{}\"\n",
                curated.curated_reason
            ));
        } else {
            let hex = captured
                .get(sc.name)
                .ok_or_else(|| format!("missing OTP output for scenario {}", sc.name))?;
            s.push_str(&format!("expected_hex = \"{hex}\"\n"));
        }

        s.push('\n');
    }

    Ok(s)
}
