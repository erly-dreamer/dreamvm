//! Differential: what a reduction costs, DREAM vs the pinned OTP 29.
//!
//! A reduction on the BEAM is one *call*, not one instruction. The pinned OTP
//! runs the `jit` emulator flavor (`erlang:system_info(emu_flavor)` answers
//! `jit`, and `erlexec` offers no `emu` build at all), so its accounting is the
//! authority here. `a.dec(FCALLS)` appears at exactly four places in
//! `erts/emulator/beam/jit/x86/`: function ingress (`i_test_yield`, which
//! `ops.tab` introduces as "Handles yielding on function ingress (rather than
//! on each call)"), `return` (`emit_return_do`), a BIF call
//! (`emit_call_light_bif_shared`), and a NIF call
//! (`emit_call_nif_yield_helper`). A tail call (`emit_i_call_only`) is a bare
//! `jmp` that charges nothing and lets the callee's prologue pay. The
//! interpreted emulator reaches the same totals from the other end, with
//! `FCALLS--` five times in its whole instruction set: four `DISPATCH` arms in
//! `emu/macros.tab` and `loop_rec_end` in `emu/msg_instrs.tab`.
//!
//! DREAM used to charge one reduction per IR instruction and call that "the
//! uniform BEAM model". It is not one: OTP charges nothing for arithmetic,
//! moves, guard tests, guard BIFs, tuple, list, map and binary construction, or
//! `try`/`catch` bookkeeping, however many of them a body contains. The
//! difference was five- to seventeen-fold depending on the instruction mix, and
//! it is observable through `process_info(P, reductions)`,
//! `statistics(reductions)`, and every process's share of a scheduler slot.
//!
//! ## Why a slope and not a count
//!
//! An absolute reduction count folds in the probe's own scaffolding: the
//! `spawn`, the two `process_info/2` samples, the loop's base case. The probe
//! runs each body at N and at 2N iterations in a fresh process and reports the
//! difference, so the constant cancels and what is left is the marginal cost of
//! exactly one loop body. At N = 1000 a body costing one reduction reports
//! 1000.
//!
//! ## The one row that still differs
//!
//! `bifcall` is the documented residual, not a passing row: a BIF reached
//! through `call_ext` costs DREAM the call instruction *plus* the BIF's own
//! `#[bif(cost = N)]` charge, where OTP's `call_light_bif` charges one and
//! `erlang:phash2/2` bumps nothing on top. Guard-position BIFs are free on both
//! (`arith` and `guardbifs` pin that). Pinning the residual here rather than
//! omitting the row means a change on either side has to come past this test.
//! See the reduction row in `docs/reference/otp-parity-gaps.md`.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

/// Iterations in the low arm of the slope. The high arm is twice this.
const N: u32 = 1000;

/// The probe. Each line is `label -> marginal reductions for N extra bodies`.
///
/// Every body ends in a tail call to itself, so each row's number includes the
/// one reduction that loop costs. Bodies are chosen to allocate little enough
/// that the collector's own reduction charge does not perturb the slope; the
/// binary-construction body that does perturb it is deliberately absent, since
/// its noise is a garbage-collection cost rather than a dispatch one.
const PROBE_SRC: &str = r#"-module(dream_reduction_model_probe).
-export([main/0, nop/2, arith/2, guards/2, tuples/2, lists_/2, maps_/2,
         trycatch/2, guardbifs/2, tailext/2, localcall/2, extcall/2,
         funcall/2, applycall/2, bifcall/2, callee/1]).

%% Marginal reductions for N further loop bodies. The scaffolding cost is
%% identical in both arms and cancels.
slope(Probe, N) ->
    measure(Probe, 2 * N) - measure(Probe, N).

measure(Probe, N) ->
    Parent = self(),
    Pid = spawn(fun() ->
        {reductions, Before} = process_info(self(), reductions),
        _ = ?MODULE:Probe(N, 0),
        {reductions, After} = process_info(self(), reductions),
        Parent ! {self(), After - Before}
    end),
    receive {Pid, D} -> D end.

report(Probe, N) ->
    io:format("~-10s-> ~p~n", [atom_to_list(Probe), slope(Probe, N)]).

main() ->
    N = NARG,
    %% Bodies that add no call. OTP charges these nothing beyond the loop's
    %% own tail call, however many instructions they contain.
    [report(P, N) || P <- [nop, arith, guards, tuples, lists_, maps_,
                           trycatch, guardbifs, tailext]],
    %% Bodies that add one call and one return.
    [report(P, N) || P <- [localcall, extcall, funcall, applycall]],
    %% The documented residual: a BIF reached through call_ext.
    report(bifcall, N),
    halt(0).

%% --- bodies that add no call ------------------------------------------------

nop(0, Acc) -> Acc;
nop(N, Acc) -> nop(N - 1, Acc).

arith(0, Acc) -> Acc;
arith(N, Acc) ->
    A = Acc + 1, B = A + 2, C = B + 3, D = C + 4, E = D + 5,
    F = E - 1, G = F - 2, H = G - 3, I = H - 4, J = I - 5,
    arith(N - 1, J).

guards(0, Acc) -> Acc;
guards(N, Acc) when is_integer(N), is_integer(Acc), N > 0, Acc >= 0 ->
    guards(N - 1, Acc).

tuples(0, Acc) -> Acc;
tuples(N, Acc) ->
    T = {N, Acc, N + Acc},
    X = element(1, T),
    _ = element(2, T),
    _ = element(3, T),
    tuples(N - 1, X).

lists_(0, Acc) -> Acc;
lists_(N, Acc) ->
    L = [1, 2, 3, 4, 5, 6, 7, 8, 9, Acc],
    [P | _] = L,
    lists_(N - 1, P).

maps_(0, Acc) -> Acc;
maps_(N, Acc) ->
    _ = #{a => 1, b => 2, c => Acc},
    maps_(N - 1, Acc).

trycatch(0, Acc) -> Acc;
trycatch(N, Acc) ->
    V = try Acc + 1 catch _:_ -> 0 end,
    trycatch(N - 1, V).

%% Guard BIFs in body position: free on both engines.
guardbifs(0, Acc) -> Acc;
guardbifs(N, Acc) ->
    _ = tuple_size({a, b, c}),
    _ = byte_size(<<1, 2, 3>>),
    _ = length([1, 2, 3]),
    _ = abs(-5),
    _ = self(),
    guardbifs(N - 1, Acc).

%% A fully-qualified tail call: still one reduction, paid by the callee.
tailext(0, Acc) -> Acc;
tailext(N, Acc) -> ?MODULE:tailext(N - 1, Acc).

%% --- bodies that add one call and one return --------------------------------

localcall(0, Acc) -> Acc;
localcall(N, Acc) -> localcall(N - 1, callee(Acc)).

extcall(0, Acc) -> Acc;
extcall(N, Acc) -> extcall(N - 1, ?MODULE:callee(Acc)).

funcall(N, Acc) ->
    F = fun(X) -> X + 1 end,
    funcall_loop(N, Acc, F).

funcall_loop(0, Acc, _F) -> Acc;
funcall_loop(N, Acc, F) -> funcall_loop(N - 1, F(Acc), F).

applycall(0, Acc) -> Acc;
applycall(N, Acc) -> applycall(N - 1, apply(?MODULE, callee, [Acc])).

%% --- the documented residual ------------------------------------------------

bifcall(0, Acc) -> Acc;
bifcall(N, Acc) -> bifcall(N - 1, erlang:phash2(Acc, 16)).

%% Big enough that the SSA inliner leaves it alone, so the call survives.
callee(X) ->
    case X band 7 of
        0 -> X + 1; 1 -> X + 2; 2 -> X + 3; 3 -> X + 4;
        4 -> X + 5; 5 -> X + 6; 6 -> X + 7; _ -> X + 8
    end.
"#;

/// Keep only the probe's own verdict lines, so banner and logging differences
/// between the engines cannot fail the comparison.
fn verdicts(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| line.contains("->"))
        .collect::<Vec<_>>()
        .join("\n")
}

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
        .args(["-eval", "dream_reduction_model_probe:main()."])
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

#[test]
fn dream_charges_reductions_per_call_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("reduction-model");
    let erlc = otp_root.join("bin").join("erlc");
    compile(
        &erlc,
        &dir,
        "dream_reduction_model_probe",
        &PROBE_SRC.replace("NARG", &N.to_string()),
    );

    let oracle = run(otp_root.join("bin").join("erl"), false, &otp_root, &dir);
    let oracle_verdicts = verdicts(&oracle);

    // State the oracle's own claims, so the comparison below cannot pass by
    // pinning DREAM to an OTP that moved. The shape is the whole point: nine
    // bodies of wildly different instruction counts all cost one reduction,
    // because none of them adds a call.
    let one = N;
    let call_and_return = 3 * N;
    for (label, expected) in [
        ("nop", one),
        ("arith", one),
        ("guards", one),
        ("tuples", one),
        ("lists_", one),
        ("maps_", one),
        ("trycatch", one),
        ("guardbifs", one),
        ("tailext", one),
        ("localcall", call_and_return),
        ("extcall", call_and_return),
        ("funcall", call_and_return),
        ("applycall", call_and_return),
        // One `call_light_bif` plus the loop's tail call.
        ("bifcall", 2 * N),
    ] {
        let expected = format!("{label:<10}-> {expected}");
        assert!(
            oracle_verdicts.contains(&expected),
            "OTP oracle drifted: expected {expected:?}\nOTP said:\n{oracle_verdicts}"
        );
    }

    let dream_output = run(support::dream_bin(), true, &otp_root, &dir);
    let dream_verdicts = verdicts(&dream_output);

    // Both engines charge the collector's own work on top of the dispatch
    // model, and a collection can fall in one arm of the slope but not the
    // other. That is worth a couple of reductions in N, never a couple of
    // hundred: the model this test pins is the difference between charging per
    // call and charging per instruction, which moves these rows by 400% to
    // 1600%. A 2% band absorbs the collector without absorbing anything else.
    let tolerance = i64::from(N) / 50;
    let mut wrong = Vec::new();
    for (label, otp_value) in rows(&oracle_verdicts) {
        let Some(dream_value) = rows(&dream_verdicts)
            .into_iter()
            .find(|(row, _)| *row == label)
            .map(|(_, value)| value)
        else {
            wrong.push(format!("{label}: DREAM reported no row"));
            continue;
        };
        // `bifcall` is the documented residual: DREAM's `call_ext` into a BIF
        // charges the call instruction and then the BIF's own
        // `#[bif(cost = N)]` on top, where OTP's `call_light_bif` charges one
        // and `phash2` adds nothing. One extra reduction per call, no more.
        let expected = if label == "bifcall" {
            otp_value + i64::from(N)
        } else {
            otp_value
        };
        if (dream_value - expected).abs() > tolerance {
            wrong.push(format!(
                "{label}: DREAM {dream_value}, expected {expected} (OTP {otp_value})"
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "DREAM must charge one reduction per call and none per ordinary \
         instruction, and its externally-called-BIF residual must stay at one \
         extra reduction per call. Rows outside the band: {wrong:#?}\n\
         === DREAM ===\n{dream_output}\n=== ORACLE ===\n{oracle}"
    );
}

/// Parse the probe's `label -> value` lines into pairs.
fn rows(verdicts: &str) -> Vec<(&str, i64)> {
    verdicts
        .lines()
        .filter_map(|line| {
            let (label, value) = line.split_once("->")?;
            Some((label.trim(), value.trim().parse().ok()?))
        })
        .collect()
}
