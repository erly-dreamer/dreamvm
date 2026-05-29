//! `gen-counters-oracle` subcommand: spot-check the v0.5 B4 `counters:*` and
//! `erlang:` time / `unique_integer` BIFs against the pinned OTP toolchain.
//!
//! # Why these BIFs share one oracle
//!
//! Both land in `dreamvm-bif-erlang` in the same chunk (B4) because they block
//! the Phoenix LiveView acceptance path: the HEEx engine hits `counters:*` on
//! every render, and the LiveView `mount/3` hits `erlang:system_time/1` +
//! `erlang:unique_integer/1`. This generator confirms the pinned OTP produces
//! the values DREAM's implementations are pinned to.
//!
//! # Spot-check policy
//!
//! Like the other oracle generators (see `persistent_term.rs`), this runs
//! representative `erl -noshell -eval` calls and asserts the output matches the
//! committed expectation. It does NOT regenerate a TOML file; the behavioural
//! proof lives in `dreamvm-bif-erlang/tests/{counters_bifs,time_bifs}.rs`, which
//! re-check DREAM against these same OTP-pinned values on every run.
//!
//! The inherently-nondeterministic BIFs (`system_time`, `unique_integer`) are
//! probed for *properties* (positivity, monotonicity, plausible range), not
//! exact values -- exactly as the Rust tests assert.

use std::process::Command;

use super::{mise_available, read_pinned_otp_version};

pub fn gen_counters_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = super::workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // --- counters: add/get accumulation ---
    // OTP: counters.erl new/2 + add/3 + get/2; erl_bif_counters.c.
    run_spot_check(
        "counters add/get accumulate",
        "R = counters:new(3, [atomics]), counters:add(R, 1, 10), \
         counters:add(R, 1, 5), io:format(\"~p~n\", [counters:get(R, 1)]), halt(0).",
        "15",
        &otp_version,
    )?;

    // --- counters: sub ---
    run_spot_check(
        "counters sub",
        "R = counters:new(2, []), counters:sub(R, 2, 7), \
         io:format(\"~p~n\", [counters:get(R, 2)]), halt(0).",
        "-7",
        &otp_version,
    )?;

    // --- counters: put overwrite ---
    run_spot_check(
        "counters put overwrites",
        "R = counters:new(1, []), counters:add(R, 1, 42), counters:put(R, 1, 100), \
         io:format(\"~p~n\", [counters:get(R, 1)]), halt(0).",
        "100",
        &otp_version,
    )?;

    // --- counters: 64-bit two's-complement wrap on overflow ---
    // OTP: counters wrap around at overflow (counters.erl moduledoc).
    run_spot_check(
        "counters wrap at i64 overflow",
        "R = counters:new(1, []), counters:put(R, 1, 16#7FFFFFFFFFFFFFFF), \
         counters:add(R, 1, 1), io:format(\"~p~n\", [counters:get(R, 1)]), halt(0).",
        "-9223372036854775808",
        &otp_version,
    )?;

    // --- counters: out-of-range index is badarg ---
    run_spot_check(
        "counters out-of-range index badarg",
        "R = counters:new(2, []), \
         try counters:get(R, 3), io:format(\"no_error~n\") \
         catch error:badarg -> io:format(\"badarg~n\") end, halt(0).",
        "badarg",
        &otp_version,
    )?;

    // --- counters:info atomics backend exposes min/max/size/memory ---
    run_spot_check(
        "counters info atomics keys",
        "I = counters:info(counters:new(5, [atomics])), \
         io:format(\"~p~n\", [{maps:get(size, I), maps:get(max, I), maps:get(min, I), is_integer(maps:get(memory, I))}]), halt(0).",
        "{5,9223372036854775807,-9223372036854775808,true}",
        &otp_version,
    )?;

    // --- counters:info write_concurrency backend: size + memory only ---
    run_spot_check(
        "counters info write_concurrency keys",
        "I = counters:info(counters:new(5, [write_concurrency])), \
         io:format(\"~p~n\", [{maps:get(size, I), maps:size(I), maps:is_key(min, I)}]), halt(0).",
        "{5,2,false}",
        &otp_version,
    )?;

    // --- convert_time_unit/3: exact flooring-division rounding ---
    // OTP source: erlang.erl convert_time_unit/3.
    run_spot_check(
        "convert_time_unit positive scale-up",
        "io:format(\"~p~n\", [erlang:convert_time_unit(1, second, millisecond)]), halt(0).",
        "1000",
        &otp_version,
    )?;
    run_spot_check(
        "convert_time_unit positive floor",
        "io:format(\"~p~n\", [erlang:convert_time_unit(1500, millisecond, second)]), halt(0).",
        "1",
        &otp_version,
    )?;
    run_spot_check(
        "convert_time_unit negative floor (not truncate)",
        "io:format(\"~p~n\", [erlang:convert_time_unit(-1500, millisecond, second)]), halt(0).",
        "-2",
        &otp_version,
    )?;
    run_spot_check(
        "convert_time_unit native is 1e9 Hz",
        "io:format(\"~p~n\", [erlang:convert_time_unit(1, second, native)]), halt(0).",
        "1000000000",
        &otp_version,
    )?;

    // --- system_time/1: plausible recent value (2020..2100 in seconds) ---
    run_spot_check(
        "system_time(second) plausible range",
        "S = erlang:system_time(second), \
         io:format(\"~p~n\", [S > 1577836800 andalso S < 4102444800]), halt(0).",
        "true",
        &otp_version,
    )?;

    // --- time_offset: integer in native units (DREAM reports 0; OTP reports an
    // integer). We assert only that OTP returns an integer, since OTP's offset
    // is nonzero and DREAM's single-node simplification is 0 -- a documented
    // additive difference, not an oracle-pinned value. ---
    run_spot_check(
        "time_offset/1 is an integer",
        "io:format(\"~p~n\", [is_integer(erlang:time_offset(second))]), halt(0).",
        "true",
        &otp_version,
    )?;

    // --- unique_integer([positive]): strictly positive ---
    run_spot_check(
        "unique_integer([positive]) is positive",
        "io:format(\"~p~n\", [erlang:unique_integer([positive]) > 0]), halt(0).",
        "true",
        &otp_version,
    )?;

    // --- unique_integer([monotonic]): strictly increasing ---
    run_spot_check(
        "unique_integer([monotonic]) strictly increases",
        "A = erlang:unique_integer([monotonic]), B = erlang:unique_integer([monotonic]), \
         io:format(\"~p~n\", [B > A]), halt(0).",
        "true",
        &otp_version,
    )?;

    // --- unique_integer/0: uniqueness across two calls ---
    run_spot_check(
        "unique_integer/0 values differ",
        "A = erlang:unique_integer(), B = erlang:unique_integer(), \
         io:format(\"~p~n\", [A =/= B]), halt(0).",
        "true",
        &otp_version,
    )?;

    // --- unique_integer/1: bad modifier is badarg ---
    run_spot_check(
        "unique_integer([bogus]) is badarg",
        "try erlang:unique_integer([bogus]), io:format(\"no_error~n\") \
         catch error:badarg -> io:format(\"badarg~n\") end, halt(0).",
        "badarg",
        &otp_version,
    )?;

    eprintln!(
        "gen-counters-oracle: all spot-checks passed against OTP {otp_version}:\n\
         - counters:add/get/sub/put + 64-bit wrap + out-of-range badarg\n\
         - counters:info backend-specific map shapes (atomics vs write_concurrency)\n\
         - erlang:convert_time_unit/3 flooring rounding + native = 1e9 Hz\n\
         - erlang:system_time/1 plausible range; time_offset/1 integer\n\
         - erlang:unique_integer positivity / monotonicity / uniqueness / badarg"
    );
    eprintln!(
        "gen-counters-oracle: behavioural proof lives in \
         dreamvm-bif-erlang/tests/{{counters_bifs,time_bifs}}.rs, re-checked vs DREAM each run. \
         See ADR 0008."
    );
    Ok(())
}

fn run_spot_check(
    label: &str,
    erlang_expr: &str,
    expected_stdout: &str,
    otp_version: &str,
) -> Result<(), String> {
    let out = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", erlang_expr])
        .output()
        .map_err(|e| format!("spawning erl -noshell for {label}: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "{label} erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }
    let actual = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if actual != expected_stdout {
        return Err(format!(
            "{label} failed: expected '{expected_stdout}', got '{actual}'\n\
             The pinned OTP ({otp_version}) may not match the committed B4 behaviour."
        ));
    }
    Ok(())
}
