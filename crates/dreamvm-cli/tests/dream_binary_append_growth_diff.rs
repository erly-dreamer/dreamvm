//! Differential: writable-binary growth for `<<Acc/binary, ...>>`, DREAM vs the
//! pinned OTP 29.
//!
//! Appending to a binary in a loop is the canonical BEAM accumulator, and OTP
//! makes it linear: an `append` or `private_append` construction segment does
//! not build a right-sized binary, it builds a WRITABLE one that over-allocates
//! and is then grown in place (`erts_bs_append_checked`,
//! `erts_bs_private_append_checked`, and `GROW_PROC_BIN_SIZE` in
//! `erts/emulator/beam/erl_bits.c`). Without that, every iteration copies the
//! whole accumulator and the loop is quadratic.
//!
//! ## Why the assertions are allocation sizes and not a clock
//!
//! A wall-clock threshold rots on a faster host and cannot tell "three times
//! faster but still quadratic" from a real fix. The over-allocation is
//! structurally observable instead: `binary:referenced_byte_size/1` reports the
//! ALLOCATION behind a binary, not the value, so the growth schedule is a
//! value the two engines can be compared on directly.
//!
//! An exact-allocation-per-append implementation reports
//! `referenced_byte_size == byte_size` at every step. An implementation that
//! over-allocates but still copies every time reports some multiple of the
//! value at every step. Only in-place growth on a geometric schedule reproduces
//! OTP's staircase, so matching the staircase pins the SHAPE, not a constant.
//!
//! `growth_steps` states the same fact as a ratio: it counts how many distinct
//! allocations one build passes through. Linear-with-doubling adds exactly one
//! step per doubling of the input; quadratic adds one per iteration.
//!
//! ## Footgun avoided here
//!
//! The accumulator functions are called directly rather than handed to a helper
//! as a fun: under `erl -noshell -eval`, wrapping one of these in a fun makes
//! the pinned OTP print nothing further and never exit. See
//! `docs/process/upstream-footguns.md`.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

/// The probe. Every line prints one verdict; nothing else is compared.
const PROBE_SRC: &str = r#"-module(dream_binary_append_probe).
-export([main/0, private/1, shared/1, steps/1, zero_source/1]).
-compile({no_inline, [id/1]}).

id(X) -> X.

r(B) -> {byte_size(B), binary:referenced_byte_size(B)}.

%% Seeded from a literal `<<>>` inside the module, so the compiler proves single
%% ownership and emits `bs_init_writable` + `private_append`.
private(N) -> priv_loop(N, <<>>).
priv_loop(0, Acc) -> Acc;
priv_loop(N, Acc) -> priv_loop(N - 1, <<Acc/binary, 0:128>>).

%% Seeded opaquely, so the compiler cannot prove single ownership and emits the
%% plain `append` segment. OTP amortises this flavour too.
shared(N) -> shared_loop(N, id(<<>>)).
shared_loop(0, Acc) -> Acc;
shared_loop(N, Acc) -> shared_loop(N - 1, <<Acc/binary, 0:128>>).

%% An empty comprehension materialises as bs_init_writable(256). The list
%% context makes private_zero's value unique while ordinary_zero keeps one
%% alias alive, forcing private_append and append respectively.
zero_source(V) -> << <<C>> || <<C:4>> <= V >>.
private_zero() -> [F] = [zero_source(<<>>) || _ <- [1]], <<F/binary, 0:0>>.
ordinary_zero() ->
    [F] = [zero_source(<<>>) || _ <- [1]],
    {F, <<F/binary, 0:0>>}.

pin_size(B) ->
    Parent = self(),
    Pid = spawn(fun() -> receive {Parent, V} -> Parent ! {self(), r(V)} end end),
    Pid ! {Parent, B},
    receive {Pid, Size} -> Size end.

%% How many DISTINCT allocations the schedule passes through on the way to N
%% appends. Each build is independent and finished before it is measured, so
%% the observation cannot change what it observes; a build that is observed
%% from inside its own loop keeps the accumulator reachable, which is a
%% different question about aliasing and not the growth schedule.
steps(N) ->
    length(lists:usort([binary:referenced_byte_size(dream_binary_append_probe:private(I))
                        || I <- lists:seq(0, N, 8)])).

%% Shapes that are not loops but still go through an append segment.
a_tiny() -> B = id(<<"abc">>), <<B/binary, 1, 2>>.
a_100() -> B = id(binary:copy(<<0>>, 100)), <<B/binary, 1, 2>>.
a_300() -> B = id(binary:copy(<<0>>, 300)), <<B/binary, 1, 2>>.
a_concat() ->
    A = id(binary:copy(<<0>>, 100)),
    C = id(binary:copy(<<1>>, 100)),
    <<A/binary, C/binary>>.
a_bits() -> B = id(<<1:4>>), <<B/bitstring, 0:4>>.
a_subbyte() -> B = id(<<1:4>>), <<B/bitstring, 0:1>>.

main() ->
    io:format("acc_private   -> ~0p~n",
              [[r(dream_binary_append_probe:private(N))
                || N <- [0, 1, 2, 4, 8, 16, 17, 31, 32, 33, 64, 65, 100, 1000, 10000]]]),
    io:format("acc_shared    -> ~0p~n",
              [[r(dream_binary_append_probe:shared(N))
                || N <- [0, 1, 2, 4, 8, 16, 17, 31, 32, 33, 64, 65, 100, 1000, 10000]]]),
    io:format("growth_steps  -> ~0p~n",
              [[dream_binary_append_probe:steps(N) || N <- [64, 256, 1024]]]),
    io:format("no_append     -> ~0p~n", [[r(id(<<1,2,3>>)), r(id(<<1,2,3,4,5>>))]]),
    io:format("a_tiny        -> ~0p~n", [r(a_tiny())]),
    io:format("a_100         -> ~0p~n", [r(a_100())]),
    io:format("a_300         -> ~0p~n", [r(a_300())]),
    io:format("a_concat      -> ~0p~n", [r(a_concat())]),
    io:format("a_bits        -> ~0p~n", [r(a_bits())]),
    io:format("a_subbyte     -> ~p ~0p~n", [bit_size(a_subbyte()), binary:referenced_byte_size(a_subbyte())]),
    io:format("zero_private  -> ~0p~n", [pin_size(private_zero())]),
    {ZeroSource, ZeroResult} = ordinary_zero(),
    io:format("zero_ordinary -> ~0p~n",
              [{pin_size(ZeroSource), pin_size(ZeroResult)}]),
    %% The accumulated VALUE must be unaffected by the allocation schedule.
    io:format("value         -> ~0p~n",
              [begin
                   V = dream_binary_append_probe:private(700),
                   {byte_size(V), erlang:crc32(V), V =:= dream_binary_append_probe:shared(700)}
               end]),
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
        .args(["-eval", "dream_binary_append_probe:main()."])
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
fn dream_binary_append_growth_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("binary-append-growth");
    let erlc = otp_root.join("bin").join("erlc");
    compile(&erlc, &dir, "dream_binary_append_probe", PROBE_SRC);

    let oracle = run(otp_root.join("bin").join("erl"), false, &otp_root, &dir);
    let oracle_verdicts = verdicts(&oracle);

    // State the oracle's own claim explicitly. Without this the comparison
    // below would still pass if a future OTP stopped over-allocating -- it
    // would just be testing something else.
    for expected in [
        // 10000 appends of 16 bytes is 160000 bytes of value behind a 294880
        // byte allocation: doubling on demand, not one allocation per append.
        "{160000,294880}",
        // Two more allocations per four-fold increase in the work: one per
        // doubling. One allocation per append would read [9,33,129].
        "growth_steps  -> [3,5,7]",
        // A construction with no append segment is exactly sized.
        "no_append     -> [{3,3},{5,5}]",
        // The smallest append still takes OTP's 256-byte floor.
        "a_tiny        -> {5,256}",
        "zero_private  -> {0,0}",
        "zero_ordinary -> {{0,256},{0,256}}",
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
        "DREAM's writable-binary growth schedule must match OTP.\n\
         DREAM raw output:\n{dream}"
    );
}
