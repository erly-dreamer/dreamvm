//! Differential: `erlang:convert_time_unit/3` with operands past `i64`,
//! DREAM vs the pinned OTP 29.
//!
//! `Time` was already arbitrary precision. The frequency was not: DREAM
//! resolved a custom time unit through an `i64`-only table, so
//! `erlang:convert_time_unit(1, 1 bsl 70, second)` raised `badarg` where OTP
//! answers `0`.
//!
//! ## The authority
//!
//! OTP's unit table is a `case` whose catch-all is a bare guard,
//! `_ when FromUnit > 0 -> FromUnit` (`erts/preloaded/src/erlang.erl`,
//! `convert_time_unit/3`), and `-type time_unit()` names `pos_integer()`, which
//! includes bignums. Nothing in that clause bounds the frequency to a machine
//! word. Only a non-positive or non-integer unit falls through to the
//! surrounding `try ... catch _:_ -> error(badarg)`.
//!
//! The rounding is the other half and is easy to get wrong in bignum
//! arithmetic. OTP computes
//!
//! ```erlang
//! case Time < 0 of true -> TU*Time - (FU - 1); false -> TU*Time end div FU
//! ```
//!
//! where `div` truncates toward zero, so the `-(FU-1)` term is what turns
//! truncation into flooring on negatives. `big_hz_neg_t` pins that with a
//! bignum `FU`, where the adjustment is itself a bignum subtraction; getting it
//! wrong yields `0` instead of `-1`.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

/// The probe. Every line prints one verdict; nothing else is compared.
const PROBE_SRC: &str = r#"-module(dream_ctu_probe).
-export([main/0]).
-compile({no_inline, [id/1]}).

id(X) -> X.

t(F) -> try F() of V -> V catch C:R -> {C, R} end.

main() ->
    %% Time past i64, both signs.
    io:format("big_time     -> ~p~n",
              [t(fun() -> erlang:convert_time_unit(id(1 bsl 100), second, native) end)]),
    io:format("neg_time     -> ~p~n",
              [t(fun() -> erlang:convert_time_unit(id(-(1 bsl 62)), second, nanosecond) end)]),
    %% Custom frequency past i64, in each position.
    io:format("big_from_hz  -> ~p~n",
              [t(fun() -> erlang:convert_time_unit(id(1), id(1 bsl 70), second) end)]),
    io:format("big_to_hz    -> ~p~n",
              [t(fun() -> erlang:convert_time_unit(id(1), second, id(1 bsl 70)) end)]),
    io:format("big_both     -> ~p~n",
              [t(fun() -> erlang:convert_time_unit(id(3), id(1 bsl 70), id(1 bsl 71)) end)]),
    %% Flooring on a negative time with a bignum divisor.
    io:format("big_hz_neg_t -> ~p~n",
              [t(fun() -> erlang:convert_time_unit(id(-5), id(1 bsl 70), second) end)]),
    %% A bignum unit is still only valid when positive, and 0 is never a unit.
    io:format("big_neg_hz   -> ~p~n",
              [t(fun() -> erlang:convert_time_unit(id(1), id(-(1 bsl 70)), second) end)]),
    io:format("zero_hz      -> ~p~n",
              [t(fun() -> erlang:convert_time_unit(id(1), id(0), second) end)]),
    %% The ordinary symbolic units must keep working.
    io:format("plain        -> ~p~n",
              [t(fun() -> erlang:convert_time_unit(id(1500), millisecond, second) end)]),
    io:format("plain_neg    -> ~p~n",
              [t(fun() -> erlang:convert_time_unit(id(-1500), millisecond, second) end)]),
    io:format("done~n"),
    halt(0).
"#;

fn compile(erlc: &Path, dir: &Path, name: &str, source: &str) {
    let path = dir.join(format!("{name}.erl"));
    std::fs::write(&path, source).expect("write probe source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&path)
        .status()
        .expect("run erlc");
    assert!(status.success(), "the pinned erlc must compile {name}.erl");
}

fn run(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> String {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    let out = command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_ctu_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off")
        .output()
        .expect("run probe");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Keep only the probe's own verdict lines, so incidental banner differences
/// between the engines cannot fail the comparison.
fn verdicts(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| line.contains("->"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn dream_convert_time_unit_matches_otp_past_i64() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("convert-time-unit-bignum");
    let erlc = otp_root.join("bin").join("erlc");
    compile(&erlc, &dir, "dream_ctu_probe", PROBE_SRC);

    let oracle = run(otp_root.join("bin").join("erl"), false, &otp_root, &dir);
    let oracle_verdicts = verdicts(&oracle);

    // State the oracle's own claim explicitly, so this file keeps testing what
    // it says it tests even if a future OTP narrows `time_unit()`.
    for expected in [
        "big_from_hz  -> 0",
        "big_to_hz    -> 1180591620717411303424",
        "big_both     -> 6",
        "big_hz_neg_t -> -1",
        "big_neg_hz   -> {error,badarg}",
        "zero_hz      -> {error,badarg}",
        "plain        -> 1",
        "plain_neg    -> -2",
    ] {
        assert!(
            oracle_verdicts.contains(expected),
            "the pinned OTP oracle must report {expected:?}; it said:\n{oracle_verdicts}"
        );
    }

    let dream = run(support::dream_bin(), true, &otp_root, &dir);
    assert_eq!(
        verdicts(&dream),
        oracle_verdicts,
        "convert_time_unit/3 must accept the same time-unit domain OTP accepts, \
         including a frequency past i64, and floor negatives the same way.\n\
         DREAM raw output:\n{dream}"
    );
}
