//! Differential for `rand` seeded draw sequences, run through the `dreamvm`
//! binary against OTP-29's own `escript`.
//!
//! ## The contract
//!
//! `rand` is a documented deterministic algorithm suite: a state seeded with a
//! given value must reproduce OTP's exact draw stream, byte for byte, for
//! anyone who pins an algorithm for reproducibility (recorded-seed property
//! tests, deterministic shuffles). DREAM implements the OTP `rand.erl`
//! generators natively (`rand.beam` cannot be IR-lowered), so this pins the
//! seeded sequence against the reference.
//!
//! ## What it covers (and the DREAM bug it closes)
//!
//! For every builtin algorithm, seeded from both the integer-hash form
//! (`rand:seed_s(Alg, 12345)`, which exercises the seed's integer hash) and the
//! three-word tuple form (`{1,2,3}`), it pins:
//!
//! - `uniform_s(N, State)` integer draws for several `N` -- including
//!   `N = 2^62 + 7`, large enough to separate a `max`-based generator's skewed
//!   `(V rem N) + 1` from a `bits`-based generator's rejection-sampled
//!   `uniform_range`.
//! - `uniform_s(State)` float draws, compared as their exact IEEE-754 bits (so
//!   the assertion is on the raw f64, never on `~p` float formatting).
//!
//! The bug this closes: DREAM aliased the legacy `exs1024` to `exs1024s`. They
//! share `exs1024_next`/`exs1024_seed` (identical raw stream), but OTP's
//! `exs1024` is a `max`-based handler (`max => 2^64`) while `exs1024s` is
//! `bits`-based (`bits => 64, weak_low_bits => 3`) -- so their float
//! (`V / 2^64` vs `(V >> 11) * 2^-53`) and integer-range (`(V rem N) + 1` vs
//! rejection sampling) derivations differ. DREAM now models `exs1024` as its
//! own `max`-based algorithm.
//!
//! Scope note: this pins `uniform_s/1,2` -- the seeded-sequence contract the
//! parity register names. `uniform_real_s`/`normal_s` on the `max`-based
//! algorithms (`exs64`, `exsplus`, `exs1024`) carry a separate, pre-existing
//! refill-path divergence from OTP and are deliberately NOT asserted here.
//!
//! Skips when the mise-pinned OTP 29.0.1 is not installed (CI without
//! `mise install`).

mod support;

use support::{
    TempFile, assert_result_lines_match, executable_tempfile, otp_root, result_lines,
    run_dream_escript, run_otp_escript,
};

/// Probe body: for every algorithm and both seed forms, emit exact integer
/// draws (over several `N`) and float draws as IEEE-754 bits.
const PROBE_BODY: &str = r#"
    Fbits = fun(F) -> <<B:64/unsigned>> = <<F/float>>, B end,
    Algs = [exsss, exsp, exrop, exs1024s, exs1024, exro928ss, exs64, exsplus],
    Seeds = [{int, 12345}, {tup, {1,2,3}}],
    Ns = [1000000, 999983, (1 bsl 62) + 7, 58],
    DrawInts =
        fun DrawInts(0, _, S, Acc) -> {lists:reverse(Acc), S};
            DrawInts(K, N, S, Acc) ->
                {V, S2} = rand:uniform_s(N, S),
                DrawInts(K - 1, N, S2, [V | Acc])
        end,
    DrawBits =
        fun DrawBits(0, S, Acc) -> {lists:reverse(Acc), S};
            DrawBits(K, S, Acc) ->
                {F, S2} = rand:uniform_s(S),
                DrawBits(K - 1, S2, [Fbits(F) | Acc])
        end,
    lists:foreach(
        fun(Alg) ->
            lists:foreach(
                fun({STag, Seed}) ->
                    lists:foreach(
                        fun(N) ->
                            S0 = rand:seed_s(Alg, Seed),
                            {Vs, _} = DrawInts(12, N, S0, []),
                            io:format("~s_~s_int_~p|~w~n", [Alg, STag, N, Vs])
                        end, Ns),
                    S1 = rand:seed_s(Alg, Seed),
                    {Bs, _} = DrawBits(12, S1, []),
                    io:format("~s_~s_fbits|~w~n", [Alg, STag, Bs])
                end, Seeds)
        end, Algs).
"#;

fn write_probe_escript() -> TempFile {
    let src = format!("#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->{PROBE_BODY}\n");
    executable_tempfile("rand-seeded", ".escript", src)
}

/// DREAM's seeded `rand` draw stream must equal OTP-29's, line for line, across
/// every builtin algorithm and both seed forms.
#[test]
#[ignore = "OTP-oracle subprocess; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_rand_seeded_sequence_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_probe_escript();

    let otp = result_lines(&run_otp_escript(&otp_root, &script, &[]));

    // Sanity: the oracle exercised the exs1024-vs-exs1024s distinction. They
    // share the raw stream but diverge on float derivation, so their float-bit
    // lines MUST differ -- guards a silently-empty or non-distinguishing oracle.
    let line = |tag: &str| otp.iter().find(|l| l.starts_with(tag)).cloned();
    let exs1024_fbits = line("exs1024_int_fbits").expect("oracle emitted exs1024 float bits");
    let exs1024s_fbits = line("exs1024s_int_fbits").expect("oracle emitted exs1024s float bits");
    assert_ne!(
        exs1024_fbits.split_once('|').map(|(_, v)| v),
        exs1024s_fbits.split_once('|').map(|(_, v)| v),
        "OTP sanity: exs1024 (max-based) and exs1024s (bits-based) must produce \
         different float streams; if equal, the probe is not distinguishing them"
    );

    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let dream = result_lines(&dream_out);

    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "rand seeded draw sequence vs OTP-29",
    );
}
