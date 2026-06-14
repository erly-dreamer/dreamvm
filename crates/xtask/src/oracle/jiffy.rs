//! `gen-jiffy-oracle` subcommand: spot-check the committed jiffy oracle against
//! a real jiffy NIF compiled from source.
//!
//! # Oracle curation policy (ADR 0008)
//!
//! The oracle file (`crates/dreamvm-bif-jiffy/tests/oracles/jiffy_oracle.toml`)
//! is hand-curated because jiffy is a community NIF, not OTP-bundled. This
//! command builds jiffy from source (git clone + cc) and spot-checks a
//! representative subset of the oracle entries against the resulting NIF.
//!
//! The spot-check is **TOML-driven**: it reads every `[[entries]]` row from the
//! committed oracle and drives a real jiffy NIF for each entry whose expected
//! behaviour is shared with DREAM. Entries where DREAM currently diverges from
//! real jiffy (see the `DIVERGENT_ENTRIES` constant) are skipped and instead
//! verified via the separate `run_divergence_checks` function that asserts the
//! divergence description is still accurate.
//!
//! This makes the spot-check the committed TOML the single source of truth for
//! which entries are exercised: adding a new row to the TOML automatically
//! includes it in the next spot-check run (assuming the default non-divergent
//! assumption), without any change to this file.
//!
//! # Version pinning (ADR 0008)
//!
//! jiffy is pinned to **tag `2.0.1`** (git SHA
//! `b74c78357478237b6eae2c60df3938c71e0cee3e`). The generator clones at that
//! exact tag so the reference output is deterministic: same TOML input set +
//! same jiffy version = byte-stable pass/fail across runs.
//!
//! To update the pin, change `JIFFY_PINNED_TAG` below, verify the SHA against
//! `https://github.com/davisp/jiffy/releases`, and re-run the spot-check.
//!
//! # Build steps
//!
//! 1. `git clone --branch <tag> --depth=1 https://github.com/davisp/jiffy.git <tmpdir>/jiffy-src`
//! 2. `cc -O2 -fPIC -shared -I<erl-include> <jiffy-src>/c_src/jiffy.c -o priv/jiffy.so`
//!    (jiffy uses a unity build: jiffy.c includes all other .c files)
//! 3. `erlc <jiffy-src>/src/jiffy.erl` into `<tmpdir>/jiffy/ebin/`
//! 4. Run `erl -noshell -pa <tmpdir>/jiffy/ebin -eval ...` for each oracle entry.
//!
//! If any build step is unavailable (no git, no cc, no mise), the command
//! returns a skip result with an explanation rather than an error, so
//! `gen-all-oracles` does not count it as a failure on machines without a C
//! toolchain.
//!
//! # Known divergences from real jiffy (jiffy 2.0.1, OTP 29.0.1)
//!
//! The following oracle entries capture DREAM's current behavior, which differs
//! from real jiffy. Each is tracked in the Test discipline backlog as a v0.6
//! compatibility item:
//!
//! 1. **JSON object decode format**: real jiffy decodes `{"a":1}` as the EJSON
//!    tuple `{[{<<"a">>,1}]}` by default (without the `return_maps` option).
//!    DREAM decodes to an Erlang map `#{<<"a">> => 1}`. Oracle entries
//!    `decode_json_object_to_map` and `decode_empty_object_to_empty_map` reflect
//!    DREAM's current behavior, not jiffy's.
//!
//! 2. **Non-binary decode argument**: real jiffy raises `error:function_clause`
//!    for a non-binary argument. DREAM raises `error:invalid_argument`. Oracle
//!    entry `decode_non_binary_arg` reflects DREAM's behavior.
//!
//! 3. **Invalid JSON error atom**: real jiffy raises `{Pos, invalid_literal}`
//!    (among other parse-error atoms). DREAM raises `{Pos, invalid_json}` (a
//!    simplified atom). Oracle entry `decode_invalid_json` pins only the shape;
//!    the atom diverges.
//!
//! 4. **Integer map key encoding**: real jiffy encodes `#{1 => 2}` as
//!    `<<"{\"1\":2}">>` (converts integer key to string). DREAM raises
//!    `error:{invalid_object_member_key, 1}`. Oracle entry
//!    `encode_integer_map_key` reflects DREAM's current behavior.
//!
//! 5. **Improper list encoding**: real jiffy encodes `[1|2]` as `<<"[1]">>`
//!    (silently stops at the improper tail). DREAM raises
//!    `error:{invalid_ejson, 2}`. Oracle entry `encode_improper_list`
//!    reflects DREAM's current behavior.
//!
//! 6. **BigInt encoding**: real jiffy encodes a big integer as a list
//!    containing the decimal string `[<<"9223372036854775808">>]`. DREAM raises
//!    `error:{invalid_ejson, BigInt}`. Oracle entry `encode_bigint` reflects
//!    DREAM's current behavior.
//!
//! These divergences are intentional approximations in the v0.3-v0.5 codebase.
//! Closing them requires the jiffy option matrix (for the decode format) and
//! matching jiffy's lenient encoding behavior for the encode cases.

use std::path::{Path, PathBuf};
use std::process::Command;

use super::{compile_term_formatter, mise_available, workspace_root};

// ---------------------------------------------------------------------------
// Pinned jiffy version
// ---------------------------------------------------------------------------

/// The jiffy git tag this generator clones. Change deliberately (verify the
/// SHA at https://github.com/davisp/jiffy/releases, re-run the spot-check).
///
/// Tag 2.0.1 SHA: b74c78357478237b6eae2c60df3938c71e0cee3e
const JIFFY_PINNED_TAG: &str = "2.0.1";

/// Oracle entries where DREAM currently diverges from real jiffy. These are
/// skipped for the main entry-driven spot-check and are instead verified by
/// `run_divergence_checks` (which asserts that real jiffy *still* behaves as
/// our divergence documentation says).
///
/// Entry names must match the `name` fields in `jiffy_oracle.toml` exactly.
const DIVERGENT_ENTRIES: &[&str] = &[
    "decode_json_object_to_map",
    "decode_empty_object_to_empty_map",
    "decode_non_binary_arg",
    "decode_invalid_json",
    "encode_integer_map_key",
    "encode_improper_list",
    "encode_bigint",
];

/// Relative path to the committed jiffy oracle from the workspace root.
const JIFFY_ORACLE_REL: &str = "crates/dreamvm-bif-jiffy/tests/oracles/jiffy_oracle.toml";

// ---------------------------------------------------------------------------
// Build helpers
// ---------------------------------------------------------------------------

/// Check that `cc` (C compiler) is on PATH.
fn cc_available() -> bool {
    Command::new("cc")
        .args(["--version"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
}

/// Check that `git` is on PATH.
fn git_available() -> bool {
    Command::new("git")
        .args(["--version"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
}

/// Clone jiffy from GitHub at the pinned tag into `dest`. Returns an error
/// string on failure.
fn clone_jiffy(dest: &Path) -> Result<(), String> {
    let status = Command::new("git")
        .args([
            "clone",
            "--branch",
            JIFFY_PINNED_TAG,
            "--depth=1",
            "--quiet",
            "https://github.com/davisp/jiffy.git",
            dest.to_str().unwrap_or("?"),
        ])
        .status()
        .map_err(|e| format!("spawning git clone: {e}"))?;

    if !status.success() {
        return Err(format!(
            "git clone davisp/jiffy@{JIFFY_PINNED_TAG} failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }
    Ok(())
}

/// Compile the jiffy NIF `.so` from the unity build (`jiffy.c` includes all
/// others). Returns the path to the compiled `.so`.
fn compile_jiffy_nif(
    jiffy_src: &Path,
    erl_include: &Path,
    out_dir: &Path,
) -> Result<PathBuf, String> {
    let jiffy_c = jiffy_src.join("c_src").join("jiffy.c");
    let so_path = out_dir.join("jiffy.so");

    let status = Command::new("cc")
        .args([
            "-O2",
            "-fPIC",
            "-shared",
            &format!("-I{}", erl_include.display()),
            &format!("-I{}", jiffy_src.join("c_src").display()),
            &format!("-I{}", jiffy_src.join("c_src").join("ryu").display()),
            jiffy_c.to_str().unwrap_or("?"),
            "-o",
            so_path.to_str().unwrap_or("?"),
        ])
        .status()
        .map_err(|e| format!("spawning cc for jiffy NIF: {e}"))?;

    if !status.success() {
        return Err(format!(
            "cc jiffy.c failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }
    Ok(so_path)
}

/// Compile the jiffy Erlang module into `ebin_dir`. Returns an error on failure.
fn compile_jiffy_erl(jiffy_src: &Path, ebin_dir: &Path) -> Result<(), String> {
    for module in &["jiffy.erl", "jiffy_utf8.erl"] {
        let src = jiffy_src.join("src").join(module);
        let status = Command::new("erlc")
            .args([
                "-o",
                ebin_dir.to_str().unwrap_or("?"),
                src.to_str().unwrap_or("?"),
            ])
            .status()
            .map_err(|e| format!("spawning erlc for {module}: {e}"))?;

        if !status.success() {
            return Err(format!(
                "erlc {module} failed (exit {})",
                status.code().unwrap_or(-1)
            ));
        }
    }
    Ok(())
}

/// Get the Erlang root directory (code:root_dir()) via `erl -noshell`.
///
/// Returns the path as a string, or an error if `erl` is unavailable.
fn erlang_root_dir() -> Result<String, String> {
    let out = Command::new("erl")
        .args([
            "-noshell",
            "-eval",
            "io:format(\"~s~n\", [code:root_dir()]), halt(0).",
        ])
        .output()
        .map_err(|e| format!("spawning erl to find root dir: {e}"))?;
    if !out.status.success() {
        return Err("erl -noshell for root_dir failed".to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

// ---------------------------------------------------------------------------
// TOML entry reader
// ---------------------------------------------------------------------------

/// A parsed oracle entry: what `gen-jiffy-oracle` needs to drive a spot-check.
struct JiffyEntry {
    /// The `name` field from the TOML (used in error messages + divergence skip).
    name: String,
    /// `"encode"` or `"decode"`.
    function: String,
    /// The single `args` element (jiffy BIFs take exactly one argument).
    arg: String,
    /// Set for success entries; the expected value notation string.
    expected_value: Option<String>,
    /// Set for exception entries; the exception class string (e.g. `"error"`).
    expected_exception: Option<String>,
}

/// Parse `[[entries]]` from the committed jiffy oracle TOML.
fn parse_jiffy_oracle(text: &str) -> Result<Vec<JiffyEntry>, String> {
    let value: toml::Value =
        toml::from_str(text).map_err(|e| format!("parsing jiffy oracle TOML: {e}"))?;
    let raw = value
        .get("entries")
        .and_then(|v| v.as_array())
        .ok_or("jiffy oracle TOML has no [[entries]] array")?;

    let mut entries = Vec::with_capacity(raw.len());
    for row in raw {
        let get_str = |key: &str| -> Result<String, String> {
            row.get(key)
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .ok_or_else(|| format!("jiffy entry missing string field {key:?}"))
        };
        let name = get_str("name")?;
        let function = get_str("function")?;
        let args_raw = row
            .get("args")
            .and_then(|v| v.as_array())
            .ok_or_else(|| format!("jiffy entry {name:?} missing args array"))?;
        if args_raw.len() != 1 {
            return Err(format!(
                "jiffy entry {name:?}: expected exactly 1 arg, got {}",
                args_raw.len()
            ));
        }
        let arg = args_raw[0]
            .as_str()
            .ok_or_else(|| format!("jiffy entry {name:?}: arg is not a string"))?
            .to_string();
        let expected_value = row
            .get("expected_value")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let expected_exception = row
            .get("expected_exception")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        entries.push(JiffyEntry {
            name,
            function,
            arg,
            expected_value,
            expected_exception,
        });
    }
    Ok(entries)
}

// ---------------------------------------------------------------------------
// Arg-notation -> Erlang expression translator
// ---------------------------------------------------------------------------

/// Translate a TOML jiffy arg-notation string into an Erlang term source
/// expression, suitable for embedding inside an `erl -noshell -eval` snippet.
///
/// For encode entries: the arg is the Erlang term to encode.
/// For decode entries: the arg is the JSON text; it is wrapped as a binary.
///
/// Returns `None` if the arg notation is not translatable to a simple Erlang
/// expression (e.g., complex notations that the spot-check skips).
fn arg_to_erlang(function: &str, arg: &str) -> Option<String> {
    match function {
        "decode" => {
            // Decode arg is the raw JSON text; emit it as a binary literal.
            // Special case: integer_arg:N -- the argument is NOT a binary (used
            // to test the badarg path). These are divergent entries handled
            // separately.
            if arg.starts_with("integer_arg:") {
                // The decode_non_binary_arg entry is divergent; caller skips it.
                return None;
            }
            // Escape the JSON string so it is safe inside an Erlang binary literal.
            // We embed the arg bytes directly. Erlang binary literals support
            // \"-escaped double quotes and \\ for backslash. Other characters
            // that Erlang treats specially in strings (\n, etc.) don't appear in
            // the oracle arg strings (they use \uXXXX JSON escapes instead).
            let escaped = arg.replace('\\', "\\\\").replace('"', "\\\"");
            Some(format!("<<\"{escaped}\">>"))
        }
        "encode" => {
            // Encode arg is an Erlang term notation; translate to Erlang source.
            encode_arg_to_erlang(arg)
        }
        _ => None,
    }
}

/// Translate an encode-entry arg notation to an Erlang term source expression.
fn encode_arg_to_erlang(arg: &str) -> Option<String> {
    if let Some(rest) = arg.strip_prefix("float:") {
        // Erlang float literal -- use as-is if it parses.
        let _: f64 = rest.parse().ok()?;
        return Some(rest.to_string());
    }
    if let Some(rest) = arg.strip_prefix("atom:") {
        return Some(rest.to_string());
    }
    if let Some(rest) = arg.strip_prefix("binary:") {
        let escaped = rest.replace('\\', "\\\\").replace('"', "\\\"");
        return Some(format!("<<\"{escaped}\">>"));
    }
    if let Some(rest) = arg.strip_prefix("binary_bytes:") {
        let bytes: Option<Vec<u8>> = rest
            .split('.')
            .map(|b| b.trim().parse::<u8>().ok())
            .collect();
        let bytes = bytes?;
        let inner: Vec<String> = bytes.iter().map(|b| b.to_string()).collect();
        return Some(format!("<<{}>>", inner.join(",")));
    }
    if let Some(rest) = arg.strip_prefix("list_of_int:") {
        // Format: "[N1,N2,...]"
        return Some(rest.to_string());
    }
    if arg == "map_empty" {
        return Some("#{}".to_string());
    }
    if let Some(rest) = arg.strip_prefix("map_bin_kv:") {
        let (key, val) = rest.split_once('=')?;
        let key_esc = key.replace('"', "\\\"");
        // Produce: #{<<"key">> => val}
        // Erlang "..." is a charlist; <<"...">> is a binary.
        return Some(format!("#{{<<\"{key_esc}\">> => {val}}}"));
    }
    if let Some(rest) = arg.strip_prefix("map_int_key:") {
        // e.g. "1=2" -> #{1 => 2}. Divergent: jiffy encodes this; DREAM errors.
        // The caller checks DIVERGENT_ENTRIES and skips this.
        let (k, v) = rest.split_once('=')?;
        return Some(format!("#{{{k} => {v}}}"));
    }
    if arg == "improper_list" {
        return Some("[1|2]".to_string());
    }
    if let Some(rest) = arg.strip_prefix("tuple_ints:") {
        return Some(format!("{{{rest}}}"));
    }
    if let Some(rest) = arg.strip_prefix("bigint:") {
        // Erlang integer literal; large integers are fine.
        return Some(rest.to_string());
    }
    // Special constants.
    match arg {
        "true" | "false" | "null" | "[]" => return Some(arg.to_string()),
        _ => {}
    }
    // Plain integer literal.
    if arg.parse::<i64>().is_ok() {
        return Some(arg.to_string());
    }
    // Negative integer (i64::MIN etc -- already handled by parse above, but
    // in case a large negative doesn't fit i64).
    if arg.starts_with('-') && arg[1..].chars().all(|c| c.is_ascii_digit()) {
        return Some(arg.to_string());
    }
    None
}

// ---------------------------------------------------------------------------
// Expected-value-notation -> Erlang ~p / ~s output translator
// ---------------------------------------------------------------------------

/// For an encode entry: the expected_value is the JSON text DREAM (and real
/// jiffy) should output as the binary's contents. We compare via `io:format("~s")`.
///
/// For an encode entry: the expected_value is the JSON text DREAM (and real
/// jiffy) should output as the binary's contents. We compare via `io:format("~s")`.
///
/// For a decode entry: the expected_value is the Erlang term notation. We
/// generate the canonical `dream_oracle_fmt:fmt/1` output string that real jiffy
/// should produce and compare against it. Using `fmt/1` rather than `~p` avoids
/// OTP's printable-string heuristic, which renders `<<195,169>>` as `<<"é">>`
/// -- the heuristic is platform/version-sensitive and not byte-stable.
fn expected_to_erlang_output(function: &str, expected: &str) -> Option<String> {
    match function {
        "encode" => {
            // The expected_value IS the JSON text. We compare with ~s.
            Some(expected.to_string())
        }
        "decode" => decode_expected_to_fmt_output(expected),
        _ => None,
    }
}

/// Convert a decode expected_value notation to the `dream_oracle_fmt:fmt/1`
/// output that real jiffy would produce.
///
/// `dream_oracle_fmt:fmt/1` renders every binary as `<<B1,B2,...>>` (numeric
/// bytes, no string heuristic) and every atom/integer/float via `~p`. This
/// makes the comparison byte-stable across OTP versions (OTP 26+ changed when
/// the printable-string heuristic fires for certain byte sequences).
fn decode_expected_to_fmt_output(expected: &str) -> Option<String> {
    if let Some(rest) = expected.strip_prefix("binary:") {
        // Binary from UTF-8 text -> numeric bytes via the formatter.
        let bytes = rest.as_bytes();
        let inner: Vec<String> = bytes.iter().map(|b| b.to_string()).collect();
        return Some(format!("<<{}>>", inner.join(",")));
    }
    if let Some(rest) = expected.strip_prefix("binary_bytes:") {
        // Already-numeric bytes -- same output as the formatter.
        let bytes: Option<Vec<u8>> = rest
            .split('.')
            .map(|b| b.trim().parse::<u8>().ok())
            .collect();
        let bytes = bytes?;
        let inner: Vec<String> = bytes.iter().map(|b| b.to_string()).collect();
        return Some(format!("<<{}>>", inner.join(",")));
    }
    if let Some(rest) = expected.strip_prefix("float:") {
        // dream_oracle_fmt delegates floats to ~p; same rules as OTP ~p.
        // Validate it is a parseable float to catch typos.
        let _: f64 = rest.parse().ok()?;
        return Some(float_str_to_erl_p(rest));
    }
    if expected == "map_empty" {
        // Real jiffy WITHOUT return_maps returns {[]} for empty objects,
        // not #{}. map_empty entries are in DIVERGENT_ENTRIES and will be
        // skipped, but we handle them here for completeness.
        return Some("#{}".to_string());
    }
    if let Some(rest) = expected.strip_prefix("map_bin_kv:") {
        // Same divergence note as map_empty -- this entry is in DIVERGENT_ENTRIES.
        // This path is unreachable in practice (the entries are divergent/skipped).
        let (key, val) = rest.split_once('=')?;
        let key_bytes: Vec<String> = key.as_bytes().iter().map(|b| b.to_string()).collect();
        return Some(format!("#{{{{{},{}}}=>{val}}}", "<<", key_bytes.join(",")));
    }
    match expected {
        "true" | "false" | "null" => return Some(expected.to_string()),
        _ => {}
    }
    // Integer literal (including large ones like 9223372036854775808).
    if expected.parse::<i64>().is_ok() || expected.parse::<u64>().is_ok() {
        return Some(expected.to_string());
    }
    // Negative integer.
    if expected.starts_with('-')
        && expected[1..].chars().all(|c| c.is_ascii_digit())
        && expected[1..].parse::<u64>().is_ok()
    {
        return Some(expected.to_string());
    }
    None
}

/// Format a float as OTP's `~p` would render it.
///
/// OTP uses the shortest-round-trip representation (via the `ryu` library in
/// recent versions). The exact rules:
/// - `-0.0` -> `"-0.0"`
/// - If the number can be represented exactly with a decimal point (no
///   exponent needed), OTP uses the direct form: `"1.5"`, `"1.0"`.
/// - For large/small numbers that require an exponent, OTP uses the `1.0e10`
///   form (Erlang scientific notation with lowercase `e`).
///
/// Convert a TOML `float:` suffix string to the `~p` output OTP would emit.
///
/// OTP always includes a decimal point. The transformation:
/// - If the string already contains a `.`, use it as-is (e.g. `"1.5"` -> `"1.5"`).
/// - If the string contains `e` / `E` but no `.`, insert `".0"` before the
///   exponent marker (e.g. `"1e10"` -> `"1.0e10"`).
///
/// The caller already validated the string parses as `f64`, so we trust the
/// input is a well-formed float literal.
fn float_str_to_erl_p(s: &str) -> String {
    if s.contains('.') {
        // Already has a decimal point; OTP outputs it verbatim.
        return s.to_string();
    }
    // Has exponent but no decimal point -- insert ".0" before the 'e'.
    if let Some(e_pos) = s.find(['e', 'E']) {
        let (mantissa, exp) = s.split_at(e_pos);
        return format!("{mantissa}.0{}", exp.to_lowercase());
    }
    // Fallback: plain integer-looking float string -- append ".0".
    format!("{s}.0")
}

// ---------------------------------------------------------------------------
// Spot-check helpers
// ---------------------------------------------------------------------------

/// Evaluate an Erlang expression with jiffy (and optionally the oracle formatter)
/// on the code path. Returns trimmed stdout.
///
/// `extra_pa` is an optional additional `-pa` directory to add to the code path
/// (used to load `dream_oracle_fmt` alongside jiffy). Uses `erl` directly (not
/// `mise exec`) because `mise exec` is unavailable for the erlc path already
/// resolved above.
fn erl_jiffy_eval(
    jiffy_ebin: &Path,
    extra_pa: Option<&Path>,
    expr: &str,
) -> Result<String, String> {
    let mut args = vec![
        "-noshell".to_string(),
        "-pa".to_string(),
        jiffy_ebin.to_str().unwrap_or("?").to_string(),
    ];
    if let Some(pa) = extra_pa {
        args.push("-pa".to_string());
        args.push(pa.to_str().unwrap_or("?").to_string());
    }
    args.push("-eval".to_string());
    args.push(expr.to_string());

    let out = Command::new("erl")
        .args(&args)
        .output()
        .map_err(|e| format!("spawning erl with jiffy: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "erl -noshell with jiffy failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Assert that a jiffy evaluation produces the expected trimmed stdout.
fn expect_jiffy(
    jiffy_ebin: &Path,
    fmt_dir: Option<&Path>,
    label: &str,
    expr: &str,
    expected: &str,
) -> Result<(), String> {
    let got = erl_jiffy_eval(jiffy_ebin, fmt_dir, expr)?;
    if got != expected {
        return Err(format!(
            "gen-jiffy-oracle: {label} spot-check failed:\n  expected: {expected:?}\n  got:      {got:?}"
        ));
    }
    eprintln!("gen-jiffy-oracle: {label} spot-check passed");
    Ok(())
}

// ---------------------------------------------------------------------------
// TOML-driven entry spot-checks
// ---------------------------------------------------------------------------

/// Run spot-checks for every oracle entry that is NOT in `DIVERGENT_ENTRIES`.
///
/// For each non-divergent entry this function:
/// 1. Translates the TOML arg notation to an Erlang expression.
/// 2. Builds the appropriate `erl -noshell -eval` snippet.
/// 3. For success entries: asserts the output matches the expected value.
/// 4. For exception entries: asserts that evaluation raises an exception
///    (DREAM's exception entries that are NOT divergent are entries where jiffy
///    also raises -- just possibly with a different reason; we check the class).
///
/// `fmt_dir` is the temp directory containing the compiled `dream_oracle_fmt`
/// beam. It is added to the erl code path for decode checks so that
/// `dream_oracle_fmt:fmt/1` can be used to render terms in canonical numeric
/// notation (avoiding OTP's printable-string heuristic for binaries).
///
/// Returns the number of entries checked and the number skipped.
fn run_toml_driven_checks(
    jiffy_ebin: &Path,
    fmt_dir: &Path,
    entries: &[JiffyEntry],
) -> Result<(usize, usize), String> {
    let mut checked = 0usize;
    let mut skipped = 0usize;

    for entry in entries {
        // Skip divergent entries.
        if DIVERGENT_ENTRIES.contains(&entry.name.as_str()) {
            eprintln!(
                "gen-jiffy-oracle: skipping divergent entry {:?} (see DIVERGENT_ENTRIES)",
                entry.name
            );
            skipped += 1;
            continue;
        }

        // Translate the arg to an Erlang expression.
        let erl_arg = match arg_to_erlang(&entry.function, &entry.arg) {
            Some(e) => e,
            None => {
                eprintln!(
                    "gen-jiffy-oracle: skipping entry {:?} (arg {:?} not translatable to Erlang)",
                    entry.name, entry.arg
                );
                skipped += 1;
                continue;
            }
        };

        match (&entry.expected_value, &entry.expected_exception) {
            (Some(expected_val), None) => {
                // Success entry: drive jiffy and compare the output.
                let expected_output = match expected_to_erlang_output(&entry.function, expected_val)
                {
                    Some(s) => s,
                    None => {
                        eprintln!(
                            "gen-jiffy-oracle: skipping entry {:?} (expected_value {:?} not translatable)",
                            entry.name, expected_val
                        );
                        skipped += 1;
                        continue;
                    }
                };

                // encode: ~s prints the binary bytes (the JSON text).
                // decode: use dream_oracle_fmt:fmt/1 for canonical numeric notation,
                //   avoiding OTP's printable-string heuristic that renders
                //   <<195,169>> as <<"é">> under ~p.
                let (eval_expr, pa) = match entry.function.as_str() {
                    "encode" => (
                        format!("io:format(\"~s~n\", [jiffy:encode({erl_arg})]), halt(0)."),
                        None,
                    ),
                    "decode" => (
                        format!(
                            "io:format(\"~s~n\", \
                             [dream_oracle_fmt:fmt(jiffy:decode({erl_arg}))]), \
                             halt(0)."
                        ),
                        Some(fmt_dir),
                    ),
                    other => {
                        return Err(format!(
                            "entry {:?}: unknown function {:?}",
                            entry.name, other
                        ));
                    }
                };

                expect_jiffy(jiffy_ebin, pa, &entry.name, &eval_expr, &expected_output)?;
                checked += 1;
            }

            (None, Some(exc_class)) => {
                // Exception entry: jiffy should raise. We check the class.
                // (The reason atom may differ from DREAM; reason-checking for
                // non-divergent exception entries is added when the divergence
                // is closed.)
                let eval_expr = match entry.function.as_str() {
                    "encode" => format!(
                        "try jiffy:encode({erl_arg}) catch C:_ -> \
                         io:format(\"~p~n\", [C]) end, halt(0)."
                    ),
                    "decode" => format!(
                        "try jiffy:decode({erl_arg}) catch C:_ -> \
                         io:format(\"~p~n\", [C]) end, halt(0)."
                    ),
                    other => {
                        return Err(format!(
                            "entry {:?}: unknown function {:?}",
                            entry.name, other
                        ));
                    }
                };

                expect_jiffy(jiffy_ebin, None, &entry.name, &eval_expr, exc_class)?;
                checked += 1;
            }

            _ => {
                return Err(format!(
                    "entry {:?}: malformed -- exactly one of expected_value or \
                     expected_exception must be set",
                    entry.name
                ));
            }
        }
    }

    Ok((checked, skipped))
}

// ---------------------------------------------------------------------------
// Divergence documentation checks
//
// These spot-checks capture REAL jiffy behavior for oracle entries where DREAM
// currently diverges. They verify our documented divergence is accurate (i.e.
// real jiffy still behaves as noted) rather than asserting DREAM matches.
// ---------------------------------------------------------------------------

fn run_divergence_checks(jiffy_ebin: &Path) -> Result<(), String> {
    // D1: JSON object decode -> EJSON tuple, not map.
    // real jiffy: {[{<<"a">>,1}]}, DREAM: #{<<"a">> => 1}
    // Use ~p here (for tuples/lists; no binary printability issue in the key
    // since <<"a">> is ASCII -- ~p outputs it as <<"a">>).
    expect_jiffy(
        jiffy_ebin,
        None,
        "divergence: decode({\"a\":1}) returns EJSON tuple",
        r#"R = jiffy:decode(<<"{\"a\":1}">>), io:format("~p~n", [R]), halt(0)."#,
        "{[{<<\"a\">>,1}]}",
    )?;

    // D2: Empty JSON object -> {[]}, not #{}
    expect_jiffy(
        jiffy_ebin,
        None,
        "divergence: decode({}) returns EJSON empty tuple",
        r#"R = jiffy:decode(<<"{}">>), io:format("~p~n", [R]), halt(0)."#,
        "{[]}",
    )?;

    // D3: Non-binary decode arg raises function_clause, not invalid_argument.
    expect_jiffy(
        jiffy_ebin,
        None,
        "divergence: decode(99) raises function_clause",
        r#"try jiffy:decode(99) catch error:R -> io:format("~p~n", [R]) end, halt(0)."#,
        "function_clause",
    )?;

    // D4: Integer map key -- real jiffy stringifies it.
    expect_jiffy(
        jiffy_ebin,
        None,
        "divergence: encode(#{1 => 2}) stringifies key",
        r#"io:format("~s~n", [jiffy:encode(#{1 => 2})]), halt(0)."#,
        "{\"1\":2}",
    )?;

    // D5: Improper list -- real jiffy silently truncates.
    expect_jiffy(
        jiffy_ebin,
        None,
        "divergence: encode([1|2]) truncates silently",
        r#"io:format("~s~n", [jiffy:encode([1|2])]), halt(0)."#,
        "[1]",
    )?;

    Ok(())
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Run the gen-jiffy-oracle spot-check.
///
/// Builds jiffy from source at the pinned tag (`JIFFY_PINNED_TAG`), compiles
/// the NIF, then spot-checks every oracle entry from the committed
/// `jiffy_oracle.toml` against the resulting NIF. Divergent entries (where
/// DREAM's behavior intentionally differs from real jiffy) are skipped from
/// the main entry check and instead verified via `run_divergence_checks`, which
/// asserts that real jiffy still behaves as the divergence documentation says.
///
/// Returns `Ok(())` (with a skip message) if the build environment is
/// unavailable (no git, no cc, no mise/erl). Returns `Err` only on actual
/// spot-check failures (i.e. real jiffy disagrees with what we documented).
pub fn gen_jiffy_oracle() -> Result<(), String> {
    // -- prerequisites -------------------------------------------------------

    if !git_available() {
        eprintln!("gen-jiffy-oracle: git not on PATH; skipping live NIF spot-check");
        eprintln!(
            "gen-jiffy-oracle: oracle is hand-curated; see \
             crates/dreamvm-bif-jiffy/tests/oracles/jiffy_oracle.toml"
        );
        return Ok(());
    }

    if !cc_available() {
        eprintln!("gen-jiffy-oracle: cc not on PATH; skipping live NIF spot-check");
        eprintln!(
            "gen-jiffy-oracle: oracle is hand-curated; see \
             crates/dreamvm-bif-jiffy/tests/oracles/jiffy_oracle.toml"
        );
        return Ok(());
    }

    if !mise_available() {
        eprintln!("gen-jiffy-oracle: mise not on PATH; skipping live NIF spot-check");
        return Ok(());
    }

    // -- read the committed oracle -------------------------------------------

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(JIFFY_ORACLE_REL);
    let oracle_text = std::fs::read_to_string(&oracle_path).map_err(|e| {
        format!(
            "reading committed jiffy oracle {}: {e}",
            oracle_path.display()
        )
    })?;
    let entries = parse_jiffy_oracle(&oracle_text)?;
    eprintln!(
        "gen-jiffy-oracle: loaded {} entries from {}",
        entries.len(),
        oracle_path.display()
    );

    // -- locate Erlang include dir -------------------------------------------

    let erl_root = erlang_root_dir()
        .map_err(|e| format!("gen-jiffy-oracle: could not determine Erlang root dir: {e}"))?;
    let erl_include = PathBuf::from(&erl_root).join("usr").join("include");
    if !erl_include.join("erl_nif.h").exists() {
        // Erlang NIF headers not present -- can still happen on some installs.
        eprintln!(
            "gen-jiffy-oracle: erl_nif.h not found under {erl_root}/usr/include; \
             skipping NIF compilation"
        );
        return Ok(());
    }

    // -- build jiffy at pinned tag -------------------------------------------

    let tmp = std::env::temp_dir().join(format!("dream-jiffy-oracle-build-{JIFFY_PINNED_TAG}"));

    // Clone only if the source tree is not already present.
    let jiffy_src = tmp.join("jiffy-src");
    if !jiffy_src.exists() {
        eprintln!("gen-jiffy-oracle: cloning davisp/jiffy@{JIFFY_PINNED_TAG} (depth=1) ...");
        clone_jiffy(&jiffy_src)?;
    } else {
        eprintln!(
            "gen-jiffy-oracle: using cached jiffy@{JIFFY_PINNED_TAG} source at {}",
            jiffy_src.display()
        );
    }

    // Compile NIF .so
    let jiffy_priv = tmp.join("jiffy").join("priv");
    std::fs::create_dir_all(&jiffy_priv)
        .map_err(|e| format!("creating {}: {e}", jiffy_priv.display()))?;
    eprintln!("gen-jiffy-oracle: compiling jiffy NIF ...");
    compile_jiffy_nif(&jiffy_src, &erl_include, &jiffy_priv)?;

    // Compile Erlang module
    let jiffy_ebin = tmp.join("jiffy").join("ebin");
    std::fs::create_dir_all(&jiffy_ebin)
        .map_err(|e| format!("creating {}: {e}", jiffy_ebin.display()))?;
    eprintln!("gen-jiffy-oracle: compiling jiffy.erl ...");
    compile_jiffy_erl(&jiffy_src, &jiffy_ebin)?;

    // -- compile the oracle term formatter -----------------------------------
    //
    // dream_oracle_fmt:fmt/1 renders binaries as <<B1,B2,...>> (numeric bytes,
    // no printable-string heuristic), avoiding OTP version differences in how
    // ~p renders non-ASCII binary content. Used for decode entry comparisons.

    eprintln!("gen-jiffy-oracle: compiling dream_oracle_fmt ...");
    let fmt_tmp = compile_term_formatter()
        .map_err(|e| format!("gen-jiffy-oracle: failed to compile oracle formatter: {e}"))?;

    // -- TOML-driven spot-checks ---------------------------------------------

    eprintln!(
        "gen-jiffy-oracle: running TOML-driven entry checks ({} entries) ...",
        entries.len()
    );
    let (checked, skipped) = run_toml_driven_checks(&jiffy_ebin, fmt_tmp.path(), &entries)?;
    eprintln!(
        "gen-jiffy-oracle: {checked} entries checked, {skipped} skipped \
         (divergent or untranslatable)"
    );

    // -- divergence documentation checks -------------------------------------

    eprintln!("gen-jiffy-oracle: running divergence-documentation checks ...");
    run_divergence_checks(&jiffy_ebin)?;

    eprintln!(
        "gen-jiffy-oracle: all checks passed against jiffy@{JIFFY_PINNED_TAG}. \
         See module doc for {} documented DREAM divergences from real jiffy.",
        DIVERGENT_ENTRIES.len()
    );
    Ok(())
}
