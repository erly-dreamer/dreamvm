//! Differential: bit-syntax construction accounting and failure causes, DREAM
//! vs the pinned OTP 29.
//!
//! Three defects, all found by `bs_construct_SUITE` once that suite became
//! reachable, all in `bs_create_bin`:
//!
//! 1. **Copying bitstring payload charged no reductions.** `<<Big/binary,
//!    Big/binary>>` cost one reduction no matter how large `Big` was, so a
//!    process building megabyte binaries held its scheduler far past its slot.
//!    OTP charges `bits / ERL_BITS_PER_REDUCTION` (1 KiB per reduction,
//!    `erts/emulator/beam/erl_bits.h`) in `erts_bs_put_binary`,
//!    `erts_bs_put_binary_all`, and the copying branches of
//!    `erts_bs_append_checked`. This is a scheduling-fairness bug as much as a
//!    parity one.
//!
//! 2. **`system_limit` carried no `error_info`.** OTP builds the EEP-54 cause
//!    map in `erts_prepare_bs_construct_fail_info` (`beam/emu/beam_emu.c`)
//!    BEFORE it ORs `EXF_HAS_EXT_INFO` into whichever reason it was handed, so
//!    an over-large segment reports `{Segment, Type, size, SizeOperand}` exactly
//!    as a `badarg` reports its own cause. DREAM raised a bare `system_limit`,
//!    which erased the "segment N of type 'T': the size ... is too large" line.
//!
//! 3. **Float segments collapsed three causes into `type`.**
//!    `erts_bs_put_float` distinguishes `type` (not a number), `no_float` (a
//!    bignum past the double range), and `invalid` (a width that is not 16, 32,
//!    or 64) -- and for `invalid` it names the WIDTH, not the value.
//!
//! ## Why this shape
//!
//! The reduction assertions are lower bounds, not equalities: OTP's own figure
//! includes whatever the surrounding loop spent, and DREAM's instruction mix
//! differs. What must hold is the ORDER OF MAGNITUDE -- thousands, not
//! single digits -- because the defect was a constant charge. The bound used
//! here is the one `bs_construct_SUITE:reductions` itself asserts.
//!
//! `id/1` defeats constant folding throughout: the compiler evaluates a literal
//! oversized segment at compile time and reports the error from a different
//! path, which would test the compiler rather than the VM.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

/// The probe. Every line prints one verdict; nothing else is compared.
const PROBE_SRC: &str = r#"-module(dream_bs_construct_probe).
-export([main/0]).
-compile({no_inline, [id/1]}).

id(I) -> I.

%% The cause tuple OTP's `format_bs_fail` puts in the top frame's error_info,
%% plus the rendered message, so a divergence in either shows up.
ei(Fun) ->
    try Fun() of
        V -> {ok, V}
    catch error:Reason:Stk ->
        [{_,_,_,Info}|_] = Stk,
        case lists:keyfind(error_info, 1, Info) of
            {error_info, #{cause := C, module := M, function := F}} ->
                Frame = [{p,x,1,[{error_info, #{cause => C, module => M, function => F}}]}],
                #{general := G} = M:F(Reason, Frame),
                {Reason, C, G};
            false ->
                {Reason, no_error_info}
        end
    end.

reds(Fun) ->
    receive after 1 -> ok end,
    {reductions,R0} = process_info(self(), reductions),
    _ = Fun(),
    {reductions,R1} = process_info(self(), reductions),
    R1 - R0.

main() ->
    TwoMeg = <<0:(2000*1024)/unit:8>>,
    %% Charged proportionally to bytes copied, so these are thousands.
    io:format("reds_put      -> ~p~n", [reds(fun() -> <<0:8,TwoMeg/binary>> end) >= 2000]),
    io:format("reds_put2     -> ~p~n", [reds(fun() -> <<0:8,TwoMeg/binary,TwoMeg/binary>> end) >= 4000]),
    io:format("reds_sized    -> ~p~n", [reds(fun() -> <<0:8,TwoMeg:(1000*1024)/binary>> end) >= 1000]),
    io:format("reds_append   -> ~p~n", [reds(fun() -> <<TwoMeg/binary,TwoMeg:(2000*1024)/binary>> end) >= 2500]),
    %% Prepare the source before measuring append, as for the large copies.
    %% id/1 prevents constant folding; literal materialization has separate
    %% work and must not be included in this small append charge.
    SmallPrefix = id(<<"abc">>),
    io:format("reds_small    -> ~p~n", [reds(fun() -> <<SmallPrefix/binary,1,2>> end) < 100]),

    io:format("sl_unit       -> ~p~n", [ei(fun() -> <<42:(1 bsl 58)/unit:255>> end)]),
    io:format("sl_shift      -> ~p~n", [ei(fun() -> <<42:(1 bsl 60)/unit:8>> end)]),
    io:format("sl_big        -> ~p~n", [ei(fun() -> <<42:(1 bsl 64)>> end)]),
    io:format("sl_binary     -> ~p~n", [ei(fun() -> B = id(<<"abc">>), <<B:(1 bsl 60)/binary-unit:8>> end)]),
    io:format("sl_signbit    -> ~p~n", [ei(fun() -> B = id(<<>>), M = id((1 bsl 59) - 1), <<B:M/binary-unit:32,0:64>> end)]),
    io:format("sl_second_seg -> ~p~n", [ei(fun() -> N = id(1 bsl 64), <<"abc", 0:N>> end)]),

    io:format("f_invalid     -> ~p~n", [ei(fun() -> <<42.0:(id(1))/float>> end)]),
    io:format("f_invalid_u8  -> ~p~n", [ei(fun() -> N = id(3), <<42.0:N/float-unit:8>> end)]),
    io:format("f_no_float    -> ~p~n", [ei(fun() -> H = id(1 bsl 1500), <<H:(id(64))/float>> end)]),
    io:format("f_type        -> ~p~n", [ei(fun() -> A = id(some_atom), <<A:64/float>> end)]),
    io:format("i_badarg      -> ~p~n", [ei(fun() -> N = id(-1), <<42:N>> end)]),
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
        .args(["-eval", "dream_bs_construct_probe:main()."])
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
fn dream_bs_construct_accounting_and_causes_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("bs-construct-parity");
    let erlc = otp_root.join("bin").join("erlc");
    compile(&erlc, &dir, "dream_bs_construct_probe", PROBE_SRC);

    let oracle = run(otp_root.join("bin").join("erl"), false, &otp_root, &dir);
    let oracle_verdicts = verdicts(&oracle);

    // State the oracle's own claim explicitly. Without this the comparison
    // below would still pass if a future OTP stopped charging reductions or
    // stopped stamping error_info -- it would just be testing something else.
    for expected in [
        "reds_put      -> true",
        "reds_put2     -> true",
        "reds_sized    -> true",
        "reds_append   -> true",
        "reds_small    -> true",
        "sl_unit       -> {system_limit,{1,integer,size,288230376151711744},",
        "f_invalid     -> {badarg,{1,float,invalid,1},",
        "f_no_float    -> {badarg,{1,float,no_float,",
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
        "DREAM's bit-syntax accounting and failure causes must match OTP.\n\
         DREAM raw output:\n{dream}"
    );
}
