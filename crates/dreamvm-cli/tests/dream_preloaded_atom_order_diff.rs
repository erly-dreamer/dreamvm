//! Small maps list atom keys in atom-table index order (`erts_cmp_flatmap_keys`), so a
//! map keyed by atoms OTP creates before any process runs (its static atoms, and those
//! its preloaded modules and static NIF libraries create) must list them as OTP does.
//! `group.erl` builds `#{stdin => _, stdout => _, stderr => _}` for `io:getopts/0`,
//! where OTP prints `stdout`, `stderr`, `stdin`.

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
