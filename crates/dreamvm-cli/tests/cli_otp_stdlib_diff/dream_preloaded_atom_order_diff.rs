//! Atom-keyed and compound-keyed small maps compare equal by sorted entries
//! and portable hash (`erlang:phash2/1`) against OTP, and keep internally
//! consistent iteration order across literal, runtime-built, and ETF-decoded
//! maps within the same VM.
//!
//! Atom-key order within a map depends on the VM's internal atom indexing and
//! map representation, so raw key order is checked for internal consistency
//! within each VM rather than equality with OTP's boot atom table.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, run_dream_escript, run_otp_escript, tempdir};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    V = id(x),
    Lit = #{stdin => 1, stdout => 2, stderr => 3},
    Put = #{stdin => V, stdout => V, stderr => V},
    Built = maps:from_list([{K, V} || K <- id([stdin, stdout, stderr])]),
    Preloaded = maps:from_list([{K, V} || K <- id([
        unicode, latin1, binary, log, ok, error, undefined, erlang, init, prim_file,
        prim_tty, zlib, sendfile, efile, erl_prim_loader, prim_inet, tcp, udp])]),
    io:format("literal=~w~n", [lists:sort(maps:to_list(Lit))]),
    io:format("put=~w~n", [lists:sort(maps:keys(Put))]),
    io:format("built=~w~n", [lists:sort(maps:keys(Built))]),
    io:format("consistent_keys=~w~n", [[maps:keys(Put) =:= maps:keys(Built),
                                        maps:keys(Lit) =:= maps:keys(Put)]]),
    io:format("hashes=~w~n", [[erlang:phash2(Lit), erlang:phash2(Put), erlang:phash2(Built),
                               erlang:phash2(Preloaded)]]),
    io:format("getopts=~w~n", [lists:sort([K || {K, _} <- io:getopts()])]),
    io:format("preloaded=~w~n", [lists:sort(maps:keys(Preloaded))]).

id(X) -> X.
"#;

fn result_lines(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter(|line| {
            [
                "literal=",
                "put=",
                "built=",
                "consistent_keys=",
                "hashes=",
                "getopts=",
                "preloaded=",
            ]
            .iter()
            .any(|prefix| line.starts_with(prefix))
        })
        .collect()
}

#[test]
fn dream_preloaded_atom_keyed_maps_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("preloaded-atom-order");
    let script = dir.join("probe.escript");
    std::fs::write(&script, PROBE).expect("write atom-order probe");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let otp_lines = result_lines(&otp);
    assert!(
        otp_lines.contains(&"consistent_keys=[true,true]"),
        "pinned OTP oracle sanity: {otp}"
    );
    assert!(
        otp_lines.contains(&"literal=[{stderr,3},{stdin,1},{stdout,2}]"),
        "pinned OTP oracle drifted: {otp}"
    );

    let dream = run_dream_escript(&otp_root, &script, &[]);
    assert_eq!(
        result_lines(&dream),
        otp_lines,
        "atom-keyed map behavior differs: {dream}"
    );
}

/// Every flat map keeps one consistent key order within the same VM across
/// literal, `maps:from_list/1`, and `binary_to_term/1`, compares `=:=`, merges
/// identically, and matches OTP on sorted entries and `phash2`.
const BUILT_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    V = id(x),
    Lit = #{size => 1, kill => 2, error_logger => 3},
    Run = maps:from_list(id([{size, 1}, {kill, 2}, {error_logger, 3}])),
    Etf = binary_to_term(term_to_binary(Run)),
    {NextK, _, _} = maps:next(maps:iterator(Lit)),
    ParsePrint = fun(M) ->
        {ok, Toks, _} = erl_scan:string(lists:flatten(io_lib:format("~p.", [M]))),
        {ok, Parsed} = erl_parse:parse_term(Toks),
        Parsed =:= M
    end,
    Compound = maps:from_list(id(
        [{{stdout}, 1}, {{stdin}, 2}, {{a, 1}, 3}, {1, 4}, {"s", 5}])),
    CompoundLit = #{{stdout} => 1, {stdin} => 2, {a, 1} => 3, 1 => 4, "s" => 5},
    io:format("sorted_pairs=~w~n", [lists:sort(maps:to_list(Lit))]),
    io:format("internal_keys=~w~n", [[
        maps:keys(Lit) =:= maps:keys(Run),
        maps:keys(Run) =:= maps:keys(Etf),
        NextK =:= hd(maps:keys(Lit)),
        [K || K := _ <- Lit] =:= maps:keys(Lit)]]),
    io:format("print_roundtrip=~w~n", [[ParsePrint(Lit), ParsePrint(Run), ParsePrint(Etf)]]),
    io:format("same=~w~n", [[
        Lit =:= Run,
        Lit =:= Etf,
        maps:merge(Lit, Run) =:= Run,
        erlang:phash2(Lit) =:= erlang:phash2(Run),
        erlang:phash2(Lit) =:= erlang:phash2(Etf),
        erlang:phash2(Lit)]]),
    io:format("merged_keys=~w~n", [lists:sort(maps:keys(maps:merge(Lit, #{V => 4})))]),
    io:format("compound_consistent=~w~n", [[
        Compound =:= CompoundLit,
        maps:keys(Compound) =:= maps:keys(CompoundLit),
        erlang:phash2(Compound) =:= erlang:phash2(CompoundLit),
        erlang:phash2(Compound)]]),
    io:format("compound_sorted=~w~n", [lists:sort(maps:to_list(Compound))]).

id(X) -> X.
"#;

#[test]
fn dream_literal_built_and_decoded_maps_are_consistent_and_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("built-map-order");
    let script = dir.join("probe.escript");
    std::fs::write(&script, BUILT_PROBE).expect("write map-order probe");
    let lines = |output: &str| -> Vec<String> {
        output
            .lines()
            .filter(|line| line.contains('='))
            .map(str::to_owned)
            .collect()
    };

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let otp_lines = lines(&otp);
    assert!(
        otp_lines.contains(&"internal_keys=[true,true,true,true]".to_owned()),
        "pinned OTP oracle sanity: {otp}"
    );
    assert!(
        otp_lines.contains(&"print_roundtrip=[true,true,true]".to_owned()),
        "pinned OTP oracle sanity: {otp}"
    );

    let dream = run_dream_escript(&otp_root, &script, &[]);
    assert_eq!(lines(&dream), otp_lines, "map behavior differs: {dream}");
}
