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
//! The spot-checks verify only the entries where DREAM's serde_json-backed
//! behavior provably matches real jiffy. Entries where known divergences exist
//! are documented below and tracked in the backlog.
//!
//! # Build steps
//!
//! 1. `git clone --depth=1 https://github.com/davisp/jiffy.git <tmpdir>/jiffy-src`
//! 2. `cc -O2 -fPIC -shared -I<erl-include> <jiffy-src>/c_src/jiffy.c -o priv/jiffy.so`
//!    (jiffy uses a unity build: jiffy.c includes all other .c files)
//! 3. `erlc <jiffy-src>/src/jiffy.erl` into `<tmpdir>/jiffy/ebin/`
//! 4. Run `erl -noshell -pa <tmpdir>/jiffy/ebin -eval ...` spot-checks.
//!
//! If any build step is unavailable (no git, no cc, no mise), the command
//! returns a skip result with an explanation rather than an error, so
//! `gen-all-oracles` does not count it as a failure on machines without a C
//! toolchain.
//!
//! # Known divergences from real jiffy (as of jiffy HEAD, OTP 29.0.1)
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

use super::{mise_available, workspace_root};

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

/// Clone jiffy from GitHub into `dest` (depth-1). Returns an error string on failure.
fn clone_jiffy(dest: &Path) -> Result<(), String> {
    let status = Command::new("git")
        .args([
            "clone",
            "--depth=1",
            "--quiet",
            "https://github.com/davisp/jiffy.git",
            dest.to_str().unwrap_or("?"),
        ])
        .status()
        .map_err(|e| format!("spawning git clone: {e}"))?;

    if !status.success() {
        return Err(format!(
            "git clone davisp/jiffy failed (exit {})",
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
// Spot-check helpers
// ---------------------------------------------------------------------------

/// Evaluate an Erlang expression with jiffy on the code path. Returns trimmed
/// stdout. Uses `erl` directly (not `mise exec`) because `mise exec` is
/// unavailable for the erlc path already resolved above.
fn erl_jiffy_eval(ebin_dir: &Path, expr: &str) -> Result<String, String> {
    let out = Command::new("erl")
        .args([
            "-noshell",
            "-pa",
            ebin_dir.to_str().unwrap_or("?"),
            "-eval",
            expr,
        ])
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
fn expect_jiffy(ebin_dir: &Path, label: &str, expr: &str, expected: &str) -> Result<(), String> {
    let got = erl_jiffy_eval(ebin_dir, expr)?;
    if got != expected {
        return Err(format!(
            "gen-jiffy-oracle: {label} spot-check failed:\n  expected: {expected:?}\n  got:      {got:?}"
        ));
    }
    eprintln!("gen-jiffy-oracle: {label} spot-check passed");
    Ok(())
}

// ---------------------------------------------------------------------------
// Encode spot-checks (oracle entries where DREAM matches real jiffy)
// ---------------------------------------------------------------------------

fn run_encode_checks(ebin_dir: &Path) -> Result<(), String> {
    // encode_integer_42
    expect_jiffy(
        ebin_dir,
        "encode(42)",
        r#"io:format("~s~n", [jiffy:encode(42)]), halt(0)."#,
        "42",
    )?;

    // encode_integer_negative
    expect_jiffy(
        ebin_dir,
        "encode(-7)",
        r#"io:format("~s~n", [jiffy:encode(-7)]), halt(0)."#,
        "-7",
    )?;

    // encode_zero
    expect_jiffy(
        ebin_dir,
        "encode(0)",
        r#"io:format("~s~n", [jiffy:encode(0)]), halt(0)."#,
        "0",
    )?;

    // encode_true
    expect_jiffy(
        ebin_dir,
        "encode(true)",
        r#"io:format("~s~n", [jiffy:encode(true)]), halt(0)."#,
        "true",
    )?;

    // encode_false
    expect_jiffy(
        ebin_dir,
        "encode(false)",
        r#"io:format("~s~n", [jiffy:encode(false)]), halt(0)."#,
        "false",
    )?;

    // encode_null
    expect_jiffy(
        ebin_dir,
        "encode(null)",
        r#"io:format("~s~n", [jiffy:encode(null)]), halt(0)."#,
        "null",
    )?;

    // encode_empty_list
    expect_jiffy(
        ebin_dir,
        "encode([])",
        r#"io:format("~s~n", [jiffy:encode([])]), halt(0)."#,
        "[]",
    )?;

    // encode_float_1_5
    expect_jiffy(
        ebin_dir,
        "encode(1.5)",
        r#"io:format("~s~n", [jiffy:encode(1.5)]), halt(0)."#,
        "1.5",
    )?;

    // encode_atom_as_string (hello atom -> "hello")
    expect_jiffy(
        ebin_dir,
        "encode(hello)",
        r#"io:format("~s~n", [jiffy:encode(hello)]), halt(0)."#,
        "\"hello\"",
    )?;

    // encode_utf8_binary_as_string
    expect_jiffy(
        ebin_dir,
        "encode(<<\"hello\">>)",
        r#"io:format("~s~n", [jiffy:encode(<<"hello">>)]), halt(0)."#,
        "\"hello\"",
    )?;

    // encode_list_of_integers
    expect_jiffy(
        ebin_dir,
        "encode([1,2,3])",
        r#"io:format("~s~n", [jiffy:encode([1,2,3])]), halt(0)."#,
        "[1,2,3]",
    )?;

    // encode_empty_map
    expect_jiffy(
        ebin_dir,
        "encode(#{})",
        r#"io:format("~s~n", [jiffy:encode(#{})]), halt(0)."#,
        "{}",
    )?;

    // encode_map_with_binary_key
    expect_jiffy(
        ebin_dir,
        "encode(#{<<\"a\">> => 1})",
        r#"io:format("~s~n", [jiffy:encode(#{<<"a">> => 1})]), halt(0)."#,
        "{\"a\":1}",
    )?;

    Ok(())
}

// ---------------------------------------------------------------------------
// Decode spot-checks (oracle entries where DREAM matches real jiffy)
// ---------------------------------------------------------------------------

fn run_decode_checks(ebin_dir: &Path) -> Result<(), String> {
    // decode_integer_42
    expect_jiffy(
        ebin_dir,
        "decode(<<\"42\">>)",
        r#"io:format("~p~n", [jiffy:decode(<<"42">>)]), halt(0)."#,
        "42",
    )?;

    // decode_true
    expect_jiffy(
        ebin_dir,
        "decode(<<\"true\">>)",
        r#"io:format("~p~n", [jiffy:decode(<<"true">>)]), halt(0)."#,
        "true",
    )?;

    // decode_false
    expect_jiffy(
        ebin_dir,
        "decode(<<\"false\">>)",
        r#"io:format("~p~n", [jiffy:decode(<<"false">>)]), halt(0)."#,
        "false",
    )?;

    // decode_null
    expect_jiffy(
        ebin_dir,
        "decode(<<\"null\">>)",
        r#"io:format("~p~n", [jiffy:decode(<<"null">>)]), halt(0)."#,
        "null",
    )?;

    // decode_float_1_5
    expect_jiffy(
        ebin_dir,
        "decode(<<\"1.5\">>)",
        r#"io:format("~p~n", [jiffy:decode(<<"1.5">>)]), halt(0)."#,
        "1.5",
    )?;

    // decode_string_to_binary
    expect_jiffy(
        ebin_dir,
        "decode(<<\"\\\"hello\\\"\">>)",
        r#"io:format("~p~n", [jiffy:decode(<<"\"hello\"">>)]), halt(0)."#,
        "<<\"hello\">>",
    )?;

    // decode_integer_negative
    expect_jiffy(
        ebin_dir,
        "decode(<<\"-7\">>)",
        r#"io:format("~p~n", [jiffy:decode(<<"-7">>)]), halt(0)."#,
        "-7",
    )?;

    // decode_zero
    expect_jiffy(
        ebin_dir,
        "decode(<<\"0\">>)",
        r#"io:format("~p~n", [jiffy:decode(<<"0">>)]), halt(0)."#,
        "0",
    )?;

    // decode_1_0_is_float
    expect_jiffy(
        ebin_dir,
        "decode(<<\"1.0\">>)",
        r#"io:format("~p~n", [jiffy:decode(<<"1.0">>)]), halt(0)."#,
        "1.0",
    )?;

    // decode_neg_zero_float
    expect_jiffy(
        ebin_dir,
        "decode(<<\"-0.0\">>)",
        r#"io:format("~p~n", [jiffy:decode(<<"-0.0">>)]), halt(0)."#,
        "-0.0",
    )?;

    // decode_1e10_is_float
    expect_jiffy(
        ebin_dir,
        "decode(<<\"1e10\">>)",
        r#"io:format("~p~n", [jiffy:decode(<<"1e10">>)]), halt(0)."#,
        "1.0e10",
    )?;

    // decode_i64_max_stays_int
    expect_jiffy(
        ebin_dir,
        "decode(<<\"9223372036854775807\">>)",
        r#"io:format("~p~n", [jiffy:decode(<<"9223372036854775807">>)]), halt(0)."#,
        "9223372036854775807",
    )?;

    // decode_i64_min_stays_int
    expect_jiffy(
        ebin_dir,
        "decode(<<\"-9223372036854775808\">>)",
        r#"io:format("~p~n", [jiffy:decode(<<"-9223372036854775808">>)]), halt(0)."#,
        "-9223372036854775808",
    )?;

    // decode_bigint_over_i64_max
    expect_jiffy(
        ebin_dir,
        "decode(<<\"9223372036854775808\">>)",
        r#"io:format("~p~n", [jiffy:decode(<<"9223372036854775808">>)]), halt(0)."#,
        "9223372036854775808",
    )?;

    Ok(())
}

// ---------------------------------------------------------------------------
// Divergence documentation checks
//
// These spot-checks capture REAL jiffy behavior for oracle entries where DREAM
// currently diverges. They verify our documented divergence is accurate (i.e.
// real jiffy still behaves as noted) rather than asserting DREAM matches.
// ---------------------------------------------------------------------------

fn run_divergence_checks(ebin_dir: &Path) -> Result<(), String> {
    // D1: JSON object decode -> EJSON tuple, not map.
    // real jiffy: {[{<<"a">>,1}]}, DREAM: #{<<"a">> => 1}
    expect_jiffy(
        ebin_dir,
        "divergence: decode({\"a\":1}) returns EJSON tuple",
        r#"R = jiffy:decode(<<"{\"a\":1}">>), io:format("~p~n", [R]), halt(0)."#,
        "{[{<<\"a\">>,1}]}",
    )?;

    // D2: Empty JSON object -> {[]}, not #{}
    expect_jiffy(
        ebin_dir,
        "divergence: decode({}) returns EJSON empty tuple",
        r#"R = jiffy:decode(<<"{}">>), io:format("~p~n", [R]), halt(0)."#,
        "{[]}",
    )?;

    // D3: Non-binary decode arg raises function_clause, not invalid_argument.
    expect_jiffy(
        ebin_dir,
        "divergence: decode(99) raises function_clause",
        r#"try jiffy:decode(99) catch error:R -> io:format("~p~n", [R]) end, halt(0)."#,
        "function_clause",
    )?;

    // D4: Integer map key -- real jiffy stringifies it.
    expect_jiffy(
        ebin_dir,
        "divergence: encode(#{1 => 2}) stringifies key",
        r#"io:format("~s~n", [jiffy:encode(#{1 => 2})]), halt(0)."#,
        "{\"1\":2}",
    )?;

    // D5: Improper list -- real jiffy silently truncates.
    expect_jiffy(
        ebin_dir,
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
/// Builds jiffy from source (GitHub), compiles the NIF, then spot-checks a
/// representative subset of oracle entries against the real NIF.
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

    // -- build jiffy ---------------------------------------------------------

    let tmp = std::env::temp_dir().join("dream-jiffy-oracle-build");

    // Clone only if the source tree is not already present.
    let jiffy_src = tmp.join("jiffy-src");
    if !jiffy_src.exists() {
        eprintln!("gen-jiffy-oracle: cloning davisp/jiffy (depth=1) ...");
        clone_jiffy(&jiffy_src)?;
    } else {
        eprintln!(
            "gen-jiffy-oracle: using cached jiffy source at {}",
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

    // -- spot-checks ---------------------------------------------------------

    let workspace_root = workspace_root()?;
    let _ = workspace_root; // referenced for future use (e.g. reading oracle TOML)

    eprintln!("gen-jiffy-oracle: running encode spot-checks ...");
    run_encode_checks(&jiffy_ebin)?;

    eprintln!("gen-jiffy-oracle: running decode spot-checks ...");
    run_decode_checks(&jiffy_ebin)?;

    eprintln!("gen-jiffy-oracle: running divergence-documentation checks ...");
    run_divergence_checks(&jiffy_ebin)?;

    eprintln!(
        "gen-jiffy-oracle: all spot-checks passed. \
         See module doc for 6 documented DREAM divergences from real jiffy."
    );
    Ok(())
}
