//! `unicode:bin_is_7bit/1`, `erts_debug:size_shared/1` DAG sharing laws,
//! OTP's gated `erts_debug` internal-state test interface, and the
//! `erts_debug` term-inspection and build-feature BIFs (`map_info/1` shape and
//! badmap contract, `copy_shared/2`, `unaligned_bitstring/2`,
//! `dist_ext_to_term/2`, `lcnt_*`, `interpreter_size/0`, `disassemble/1`,
//! `instructions/0`, and `dirty/3`), against the pinned OTP.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;

const WALL: Duration = Duration::from_secs(30);
const MODULE: &str = "erts_debug_surface";
const NORMALIZED_MODULE: &str = "erts_debug_surface_normalized";

const NORMALIZED_SRC: &str = r#"
-module(erts_debug_surface_normalized).
-export([size_shared/0, map_info/0, copy_shared/0]).

size_shared() ->
    Rows = erts_debug_surface:size_shared(),
    {Pairs, [LitSize]} = lists:split(length(Rows) - 1, Rows),
    [T, L, Nested, Floats, Bigs, M, Atom, Int, Nil] = Pairs,
    [begin true = S > 0 andalso S =< F end || {S, F} <- [T, L, Nested, Floats, Bigs, M]],
    [begin true = S < F end || {S, F} <- [L, Nested, Floats, Bigs, M]],
    [begin {0, 0} = Pair end || Pair <- [Atom, Int, Nil]],
    true = (LitSize =:= 0),
    true.

map_info() ->
    Ints = [maps:from_list([{K, K} || K <- lists:seq(1, N)])
            || N <- [33, 40, 100, 257, 1000, 5000]],
    Others = [maps:from_list([{K, 1} || K <- Ks])
              || Ks <- [[integer_to_binary(N) || N <- lists:seq(1, 700)],
                        [float(N) || N <- lists:seq(1, 64)],
                        [N bsl 70 || N <- lists:seq(1, 90)],
                        [[N, N] || N <- lists:seq(1, 50)]]],
    Removed = maps:without(lists:seq(1, 900), lists:nth(5, Ints)),
    MapResults = [begin
        Info = erts_debug:map_info(Map), % parity-hygiene: ok (badmap and list shape contract)
        is_list(Info) andalso Info =/= [] andalso
            lists:all(fun({K, _}) -> is_atom(K); (_) -> false end, Info)
    end || Map <- Ints ++ Others ++ [Removed]],
    FlatBad = [try erts_debug:map_info(Flat) % parity-hygiene: ok (badmap and list shape contract)
               catch C:R -> {C, R} end || Flat <- [#{a => 1}, #{}]],
    Bad = try erts_debug:map_info(not_a_map) % parity-hygiene: ok (badmap and list shape contract)
          catch C:R -> {C, R} end,
    {lists:all(fun(B) -> B end, MapResults), FlatBad, Bad}.

copy_shared() ->
    Rows = erts_debug_surface:copy_shared(),
    {Entries, [LitSame, BadArg]} = lists:split(length(Rows) - 2, Rows),
    Normalized = [begin
        {CopyLits, Eq, SizeShared, FlatSize, Same} = Entry,
        SizeOk = (SizeShared =:= 0 andalso FlatSize =:= 0)
            orelse (not CopyLits andalso SizeShared =:= 0 andalso FlatSize > 0)
            orelse (SizeShared > 0 andalso SizeShared =< FlatSize),
        {CopyLits, Eq, SizeOk, Same}
    end || Entry <- Entries],
    {Normalized, LitSame, BadArg}.
"#;

fn compact(output: &str) -> String {
    output
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect()
}

fn compare_module_entry(module: &str, entry: &str, eval: &str) {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let directory = support::tempdir("erts-debug-surface");
    std::fs::write(
        directory.join(format!("{MODULE}.beam")),
        dreamvm_test_support::fixtures::fixture_bytes(MODULE),
    )
    .expect("stage the committed erts_debug_surface fixture");
    if module == NORMALIZED_MODULE {
        support::erlc(
            &otp.root().join("bin").join("erlc"),
            &directory,
            &[(NORMALIZED_MODULE, NORMALIZED_SRC)],
        );
    }

    let mut reference = Command::new(otp.executable("erl").expect("pinned erl"));
    reference
        .args(["-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(&directory)
        .args(["-eval", eval]);
    let oracle = support::run_bounded(reference, WALL);
    assert!(
        !oracle.timed_out && oracle.status.success(),
        "C BEAM {entry} failed: {:?}, timed out: {}\nstdout:\n{}\nstderr:\n{}",
        oracle.status,
        oracle.timed_out,
        oracle.stdout,
        oracle.stderr
    );

    let mut command = Command::new(support::dream_bin());
    command
        .args(["erl", "-noshell", "-pz"])
        .arg(&directory)
        .args(["-eval", eval])
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    let dream = support::run_bounded(command, WALL);
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM {entry} failed: {:?}, timed out: {}\nstdout:\n{}\nstderr:\n{}",
        dream.status,
        dream.timed_out,
        dream.stdout,
        dream.stderr
    );
    assert_eq!(
        compact(&dream.stdout),
        compact(&oracle.stdout),
        "erts_debug_surface {entry} differs\nDREAM stderr:\n{}\nC BEAM stderr:\n{}",
        dream.stderr,
        oracle.stderr
    );
}

fn compare_entry(entry: &str) {
    let eval = format!("io:format(\"~0p~n\", [{MODULE}:run({entry})]), halt(0).");
    compare_module_entry(MODULE, entry, &eval);
}

fn compare_normalized(entry: &str) {
    let eval = format!("io:format(\"~0p~n\", [{NORMALIZED_MODULE}:{entry}()]), halt(0).");
    compare_module_entry(NORMALIZED_MODULE, entry, &eval);
}

#[test]
fn bin_is_7bit_matches_otp() {
    compare_entry("bin_is_7bit");
}

#[test]
fn erts_debug_size_shared_obeys_dag_sharing_laws_like_otp() {
    compare_normalized("size_shared");
}

#[test]
fn internal_state_interface_is_gated_like_otp() {
    compare_entry("internal_state");
}

#[test]
fn map_info_returns_non_empty_proplist_and_badmap_like_otp() {
    compare_normalized("map_info");
}

#[test]
fn copy_shared_keeps_sharing_and_literals_like_otp() {
    compare_normalized("copy_shared");
}

#[test]
fn unaligned_bitstring_matches_otp() {
    compare_entry("unaligned_bitstring");
}

#[test]
fn dist_ext_to_term_resolves_atom_cache_refs_like_otp() {
    compare_entry("dist_ext_to_term");
}

#[test]
fn build_feature_queries_and_normal_dirty_ops_match_otp() {
    compare_entry("build_features");
}

#[test]
fn instructions_and_dirty_scheduler_tests_refuse_on_dream() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let eval = "io:format(\"~0p~n\", [[erts_debug:instructions()] ++ \
                [try F() catch C:R -> {C, R} end || F <- \
                 [fun() -> erts_debug:dirty_cpu(scheduler, type) end, \
                  fun() -> erts_debug:dirty_io(scheduler, type) end, \
                  fun() -> erts_debug:dirty(dirty_cpu, scheduler, type) end, \
                  fun() -> erts_debug:dirty(normal, copy, x) end, \
                  fun() -> erts_debug:dirty(normal, wait, 1) end]]]), halt(0).";
    let mut command = Command::new(support::dream_bin());
    command
        .args(["erl", "-noshell", "-eval", eval])
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    let dream = support::run_bounded(command, WALL);
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM failed: {:?}\nstdout:\n{}\nstderr:\n{}",
        dream.status,
        dream.stdout,
        dream.stderr
    );
    assert_eq!(
        compact(&dream.stdout),
        "[[],{error,notsup},{error,notsup},{error,notsup},{error,notsup},{error,notsup}]"
    );
}
