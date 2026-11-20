//! Small maps list atom keys in atom-table index order (`erts_cmp_flatmap_keys`), so a
//! map keyed by atoms OTP creates before any process runs (its static atoms, and those
//! its preloaded modules and static NIF libraries create) must list them as OTP does.
//! `group.erl` builds `#{stdin => _, stdout => _, stderr => _}` for `io:getopts/0`,
//! where OTP prints `stdout`, `stderr`, `stdin`. Every way of building a flat map must
//! also store its keys in that one order.

mod support;

use support::{otp_root, run_dream_escript, run_otp_escript, tempdir};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    V = id(x),
    io:format("literal=~w~n", [maps:to_list(#{stdin => 1, stdout => 2, stderr => 3})]),
    io:format("put=~w~n", [maps:keys(#{stdin => V, stdout => V, stderr => V})]),
    io:format("built=~w~n", [maps:keys(maps:from_list([{K, V} || K <- id([stdin, stdout, stderr])]))]),
    io:format("getopts=~w~n", [[K || {K, _} <- io:getopts()]]),
    io:format("preloaded=~w~n", [maps:keys(maps:from_list([{K, V} || K <- id([
        unicode, latin1, binary, log, ok, error, undefined, erlang, init, prim_file,
        prim_tty, zlib, sendfile, efile, erl_prim_loader, prim_inet, tcp, udp])]))]).

id(X) -> X.
"#;

fn result_lines(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter(|line| {
            ["literal=", "put=", "built=", "getopts=", "preloaded="]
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
    let expected = [
        "literal=[{stdout,2},{stderr,3},{stdin,1}]",
        "put=[stdout,stderr,stdin]",
        "built=[stdout,stderr,stdin]",
        "getopts=[expand_fun,echo,line_history,log,binary,encoding,terminal,stdout,stderr,stdin]",
        "preloaded=[error,undefined,binary,erlang,init,latin1,ok,unicode,log,prim_file,tcp,udp,\
         sendfile,prim_tty,zlib,erl_prim_loader,prim_inet,efile]",
    ];
    assert_eq!(
        result_lines(&otp),
        expected,
        "pinned OTP oracle drifted: {otp}"
    );

    let dream = run_dream_escript(&otp_root, &script, &[]);
    assert_eq!(
        result_lines(&dream),
        expected,
        "atom-keyed map order differs: {dream}"
    );
}

/// Every flat map stores its keys in one order (atoms by atom index, anything else by term
/// order), however it was built: a literal, `maps:from_list/1`, or `binary_to_term/1`. So
/// printing, iteration and `maps:keys/1` agree, and maps from different sources compare
/// and merge alike.
const BUILT_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    V = id(x),
    Lit = #{size => 1, kill => 2, error_logger => 3},
    Run = maps:from_list(id([{size, 1}, {kill, 2}, {error_logger, 3}])),
    Etf = binary_to_term(term_to_binary(Run)),
    io:format("keys=~w~n", [[maps:keys(Lit), maps:keys(Run), maps:keys(Etf)]]),
    io:format("print_literal=~p~n", [Lit]),
    io:format("print_built=~p~n", [Run]),
    {K, _, _} = maps:next(maps:iterator(Lit)),
    io:format("next=~w~n", [K]),
    io:format("same=~w~n", [[Lit =:= Run, maps:merge(Lit, Run) =:= Run,
                             maps:keys(maps:merge(Lit, #{V => 4}))]]),
    io:format("compound=~w~n", [maps:keys(maps:from_list(id(
        [{{stdout}, 1}, {{stdin}, 2}, {{a, 1}, 3}, {1, 4}, {"s", 5}])))]),
    io:format("compound_literal=~w~n",
              [maps:keys(#{{stdout} => 1, {stdin} => 2, {a, 1} => 3, 1 => 4, "s" => 5})]).

id(X) -> X.
"#;

#[test]
fn dream_literal_built_and_decoded_maps_share_otp_key_order() {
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
    let expected = [
        "keys=[[error_logger,kill,size],[error_logger,kill,size],[error_logger,kill,size]]",
        "print_literal=#{error_logger => 3,kill => 2,size => 1}",
        "print_built=#{error_logger => 3,kill => 2,size => 1}",
        "next=error_logger",
        "same=[true,true,[error_logger,kill,size,x]]",
        "compound=[1,{stdin},{stdout},{a,1},[115]]",
        "compound_literal=[1,{stdin},{stdout},{a,1},[115]]",
    ];
    assert_eq!(lines(&otp), expected, "pinned OTP oracle drifted: {otp}");

    let dream = run_dream_escript(&otp_root, &script, &[]);
    assert_eq!(lines(&dream), expected, "map key order differs: {dream}");
}
