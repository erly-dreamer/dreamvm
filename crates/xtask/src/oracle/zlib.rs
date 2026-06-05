//! `gen-zlib-oracle` subcommand: spot-check the committed zlib oracle against
//! the pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file (`crates/dreamvm-bif-erlang/tests/oracles/zlib_oracle.toml`)
//! is curated by the maintainer and verified against OTP 29.0.1. This command
//! does NOT regenerate the file from scratch; per ADR 0008, the oracle is the
//! committed proof and should only be updated via a deliberate regeneration when
//! the OTP version is bumped.
//!
//! # Spot-check
//!
//! Runs the following `erl -noshell -eval` snippets against the mise-pinned OTP:
//!
//! 1. `zlib:compress(<<"hello zlib">>)` -- verify the output bytes match the
//!    committed oracle hex.
//! 2. `zlib:uncompress(<<committed-compressed-bytes>>)` -- verify OTP recovers
//!    the original input.
//! 3. `zlib:gzip(<<"hello gzip">>)` -- same shape as compress.
//! 4. `zlib:gunzip(<<committed-gzip-bytes>>)` -- same shape as uncompress.
//! 5. `zlib:zip(<<"hello raw deflate">>)` -- raw deflate.
//! 6. `zlib:unzip(<<committed-zip-bytes>>)` -- raw inflate.
//!
//! If any spot-check fails, the oracle is out of date with the pinned OTP and
//! needs to be regenerated (update the hex values + provenance block).

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

/// Run the gen-zlib-oracle spot-check.
pub fn gen_zlib_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // ---------------------------------------------------------------------------
    // Spot-check 1: zlib:compress(<<"hello zlib">>)
    //
    // Oracle: 789ccb48cdc9c957a8cac94c0200159503e6
    // ---------------------------------------------------------------------------
    let expr_compress = r#"
Hex = fun(B) -> lists:flatten([io_lib:format("~2.16.0b",[X]) || <<X>> <= B]) end,
Out = zlib:compress(<<"hello zlib">>),
io:format("~s~n", [Hex(Out)]),
halt(0).
"#;
    let result_compress = run_erl(expr_compress)
        .map_err(|e| format!("zlib:compress spot-check spawn failed: {e}"))?;
    const COMPRESS_HELLO: &str = "789ccb48cdc9c957a8cac94c0200159503e6";
    if result_compress != COMPRESS_HELLO {
        return Err(format!(
            "zlib:compress(<<\"hello zlib\">>) spot-check failed:\n  \
             expected: {COMPRESS_HELLO}\n  \
             got:      {result_compress}\n  \
             The pinned OTP ({otp_version}) may not match the committed oracle."
        ));
    }
    eprintln!(
        "gen-zlib-oracle: compress(\"hello zlib\") spot-check passed against OTP {otp_version}"
    );

    // ---------------------------------------------------------------------------
    // Spot-check 2: zlib:uncompress(<< committed compressed bytes >>)
    //
    // Feed the oracle hex back in and verify we get the original.
    // ---------------------------------------------------------------------------
    let expr_uncompress = r#"
Compressed = <<16#78,16#9c,16#cb,16#48,16#cd,16#c9,16#c9,16#57,
               16#a8,16#ca,16#c9,16#4c,16#02,16#00,16#15,16#95,16#03,16#e6>>,
Out = zlib:uncompress(Compressed),
io:format("~s~n", [binary_to_list(Out)]),
halt(0).
"#;
    let result_uncompress = run_erl(expr_uncompress)
        .map_err(|e| format!("zlib:uncompress spot-check spawn failed: {e}"))?;
    if result_uncompress != "hello zlib" {
        return Err(format!(
            "zlib:uncompress spot-check failed:\n  \
             expected: \"hello zlib\"\n  \
             got:      {result_uncompress:?}\n  \
             The pinned OTP ({otp_version}) may not match the committed oracle."
        ));
    }
    eprintln!(
        "gen-zlib-oracle: uncompress(compressed(\"hello zlib\")) spot-check passed against OTP {otp_version}"
    );

    // ---------------------------------------------------------------------------
    // Spot-check 3: zlib:gzip(<<"hello gzip">>)
    //
    // Oracle: 1f8b0800000000000003cb48cdc9c95748afca2c0000196ad2df0a000000
    // ---------------------------------------------------------------------------
    let expr_gzip = r#"
Hex = fun(B) -> lists:flatten([io_lib:format("~2.16.0b",[X]) || <<X>> <= B]) end,
Out = zlib:gzip(<<"hello gzip">>),
io:format("~s~n", [Hex(Out)]),
halt(0).
"#;
    let result_gzip =
        run_erl(expr_gzip).map_err(|e| format!("zlib:gzip spot-check spawn failed: {e}"))?;
    const GZIP_HELLO: &str = "1f8b0800000000000003cb48cdc9c95748afca2c0000196ad2df0a000000";
    if result_gzip != GZIP_HELLO {
        return Err(format!(
            "zlib:gzip(<<\"hello gzip\">>) spot-check failed:\n  \
             expected: {GZIP_HELLO}\n  \
             got:      {result_gzip}\n  \
             The pinned OTP ({otp_version}) may not match the committed oracle."
        ));
    }
    eprintln!("gen-zlib-oracle: gzip(\"hello gzip\") spot-check passed against OTP {otp_version}");

    // ---------------------------------------------------------------------------
    // Spot-check 4: zlib:gunzip(<< oracle gzip bytes >>)
    // ---------------------------------------------------------------------------
    let expr_gunzip = r#"
Compressed = <<16#1f,16#8b,16#08,16#00,16#00,16#00,16#00,16#00,
               16#00,16#03,16#cb,16#48,16#cd,16#c9,16#c9,16#57,
               16#48,16#af,16#ca,16#2c,16#00,16#00,16#19,16#6a,
               16#d2,16#df,16#0a,16#00,16#00,16#00>>,
Out = zlib:gunzip(Compressed),
io:format("~s~n", [binary_to_list(Out)]),
halt(0).
"#;
    let result_gunzip =
        run_erl(expr_gunzip).map_err(|e| format!("zlib:gunzip spot-check spawn failed: {e}"))?;
    if result_gunzip != "hello gzip" {
        return Err(format!(
            "zlib:gunzip spot-check failed:\n  \
             expected: \"hello gzip\"\n  \
             got:      {result_gunzip:?}\n  \
             The pinned OTP ({otp_version}) may not match the committed oracle."
        ));
    }
    eprintln!(
        "gen-zlib-oracle: gunzip(gzip(\"hello gzip\")) spot-check passed against OTP {otp_version}"
    );

    // ---------------------------------------------------------------------------
    // Spot-check 5: zlib:zip(<<"hello raw deflate">>)
    //
    // Oracle: cb48cdc9c957284a2c5748494dcb492c490500
    // ---------------------------------------------------------------------------
    let expr_zip = r#"
Hex = fun(B) -> lists:flatten([io_lib:format("~2.16.0b",[X]) || <<X>> <= B]) end,
Out = zlib:zip(<<"hello raw deflate">>),
io:format("~s~n", [Hex(Out)]),
halt(0).
"#;
    let result_zip =
        run_erl(expr_zip).map_err(|e| format!("zlib:zip spot-check spawn failed: {e}"))?;
    const ZIP_HELLO: &str = "cb48cdc9c957284a2c5748494dcb492c490500";
    if result_zip != ZIP_HELLO {
        return Err(format!(
            "zlib:zip(<<\"hello raw deflate\">>) spot-check failed:\n  \
             expected: {ZIP_HELLO}\n  \
             got:      {result_zip}\n  \
             The pinned OTP ({otp_version}) may not match the committed oracle."
        ));
    }
    eprintln!(
        "gen-zlib-oracle: zip(\"hello raw deflate\") spot-check passed against OTP {otp_version}"
    );

    // ---------------------------------------------------------------------------
    // Spot-check 6: zlib:unzip(<< oracle raw-deflate bytes >>)
    // ---------------------------------------------------------------------------
    let expr_unzip = r#"
Compressed = <<16#cb,16#48,16#cd,16#c9,16#c9,16#57,16#28,16#4a,
               16#2c,16#57,16#48,16#49,16#4d,16#cb,16#49,16#2c,
               16#49,16#05,16#00>>,
Out = zlib:unzip(Compressed),
io:format("~s~n", [binary_to_list(Out)]),
halt(0).
"#;
    let result_unzip =
        run_erl(expr_unzip).map_err(|e| format!("zlib:unzip spot-check spawn failed: {e}"))?;
    if result_unzip != "hello raw deflate" {
        return Err(format!(
            "zlib:unzip spot-check failed:\n  \
             expected: \"hello raw deflate\"\n  \
             got:      {result_unzip:?}\n  \
             The pinned OTP ({otp_version}) may not match the committed oracle."
        ));
    }
    eprintln!(
        "gen-zlib-oracle: unzip(zip(\"hello raw deflate\")) spot-check passed against OTP {otp_version}"
    );

    eprintln!("gen-zlib-oracle: all spot-checks passed; oracle valid against OTP {otp_version}");
    eprintln!(
        "gen-zlib-oracle: to regenerate the oracle after an OTP bump, update \
         crates/dreamvm-bif-erlang/tests/oracles/zlib_oracle.toml manually \
         and update the provenance block. See ADR 0008."
    );
    Ok(())
}

/// Run a single `erl -noshell -eval` expression and return the trimmed stdout.
fn run_erl(expr: &str) -> Result<String, std::io::Error> {
    let out = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", expr])
        .output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(std::io::Error::other(format!(
            "erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}
