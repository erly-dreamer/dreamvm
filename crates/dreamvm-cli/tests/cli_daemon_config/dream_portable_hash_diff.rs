//! Real BEAM differential for the selected portable hash BIFs.
//!
//! OTP 29.0.5 `erts/emulator/test/hash_SUITE.erl::basic_test/0` pins the
//! legacy `phash/2` value for `{a,b,c}`. The same loaded module exercises
//! the default and full-width `phash2` forms and the legacy range bounds.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

const PROBE: &str = r#"-module(dream_portable_hash_probe).
-export([main/0, id/1]).
-compile({no_inline, [id/1]}).

id(X) -> X.

main() ->
    Term = id({a,b,c}),
    Full = id(1 bsl 32),
    io:format("phash2_default|~p~n", [erlang:phash2(Term)]),
    io:format("phash2_full|~p~n", [erlang:phash2(Term, Full)]),
    io:format("phash2_big|~p~n", [erlang:phash2(id(1 bsl 59))]),
    io:format("phash_full|~p~n", [erlang:phash(Term, Full)]),
    io:format("phash_ten|~p~n", [erlang:phash(Term, id(10))]),
    Bad = try erlang:phash(Term, id(0)) of
              _ -> accepted
          catch error:badarg -> badarg
          end,
    io:format("phash_bad_zero|~p~n", [Bad]),
    halt(0).
"#;

fn run(binary: &Path, dream: bool, otp_root: &Path, code_dir: &Path) -> String {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    let output = command
        .args(["-noshell", "-pa"])
        .arg(code_dir)
        .args(["-eval", "dream_portable_hash_probe:main()."])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .output()
        .expect("run portable hash probe");
    assert!(
        output.status.success(),
        "portable hash probe failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.starts_with("phash"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn selected_portable_hash_matches_pinned_otp() {
    let Some(otp_root) = support::otp_root() else {
        return;
    };
    let code_dir = support::tempdir("portable-hash");
    let source = code_dir.join("dream_portable_hash_probe.erl");
    std::fs::write(&source, PROBE).expect("write portable hash probe");
    let compilation = Command::new(otp_root.join("bin/erlc"))
        .arg("-o")
        .arg(&*code_dir)
        .arg(&source)
        .output()
        .expect("compile portable hash probe with pinned OTP");
    assert!(
        compilation.status.success(),
        "pinned erlc failed: {}",
        String::from_utf8_lossy(&compilation.stderr)
    );

    let oracle = run(&otp_root.join("bin/erl"), false, &otp_root, &code_dir);
    assert_eq!(
        oracle,
        "phash2_default|113425870\nphash2_full|113425870\nphash2_big|26969617\nphash_full|685556714\nphash_ten|4\nphash_bad_zero|badarg"
    );
    let dream = run(&support::dream_bin(), true, &otp_root, &code_dir);
    assert_eq!(dream, oracle);
}

// OTP 29.1.2 rejects duplicate RECORD_EXT field names with `error:badarg` and
// canonicalizes distinct-field native records consistently across `phash2` and GC.
// Keep field atoms out of this module's atom table so their relative insertion
// order is authored identically by the actual runtime on both engines.
const REPEATED_RECORD_PROBE: &str = r#"-module(dream_portable_hash_probe).
-export([main/0]).
-compile({no_inline, [id/1]}).

id(X) -> X.

main() ->
    F = id(<<"dream_native_record_dup_f">>),
    G = id(<<"dream_native_record_dup_g">>),
    H = id(<<"dream_native_record_dup_h">>),
    put(record_field_first, binary_to_atom(F, utf8)),
    put(record_field_second, binary_to_atom(G, utf8)),
    put(record_field_third, binary_to_atom(H, utf8)),
    DupCases = [{adjacent, [F,F], [1,2], 0},
                {reversed, [F,F], [2,1], 0},
                {interspersed, [G,F,G,F], [11,22,33,44], 0},
                {exported, [G,F,G,F], [11,22,33,44], 1},
                {multiplicity, [F,F,F,F,F], [1,2,3,4,5], 0}],
    lists:foreach(fun probe_dup/1, DupCases),
    ValidCases = [{ordered, [F,G], [1,2], 0},
                  {reordered, [G,F], [2,1], 0},
                  {three_local, [H,F,G], [33,11,22], 0},
                  {three_exported, [H,F,G], [33,11,22], 1}],
    lists:foreach(fun probe_valid/1, ValidCases),
    halt(0).

wire(Fields, Values, Flags) ->
    FieldBytes = iolist_to_binary([atom_bytes(F) || F <- Fields]),
    ValueBytes = iolist_to_binary([value_bytes(V) || V <- Values]),
    Count = length(Fields),
    <<131,67,Count:32,Flags,119,1,$m,119,1,$r,
      FieldBytes/binary,ValueBytes/binary>>.

probe_dup({Name, Fields, Values, Flags}) ->
    Wire = wire(Fields, Values, Flags),
    Res = try binary_to_term(Wire) of
              _ -> accepted
          catch error:badarg -> badarg
          end,
    io:format("phash_record_dup_~p|~p~n", [Name, Res]).

probe_valid({Name, Fields, Values, Flags}) ->
    Wire = wire(Fields, Values, Flags),
    Original = self(),
    put(record_hash_owner, Original),
    self() ! {record_hash_unread, Name},
    Record = binary_to_term(Wire),
    Before = hash(Record),
    true = erlang:garbage_collect(),
    After = hash(Record),
    true = (Original =:= self()),
    Original = get(record_hash_owner),
    receive {record_hash_unread, Name} -> ok end,
    io:format("phash_record_~p|~p~n",
              [Name, {Before =:= After, Before}]),
    io:format("phash_record_print_~p|~ts~n",
              [Name, erts_internal:term_to_string(Record)]).

atom_bytes(Name) -> <<119,(byte_size(Name)),Name/binary>>.
value_bytes(Value) ->
    <<131,Encoded/binary>> = term_to_binary(Value),
    Encoded.
hash(Record) ->
    try erlang:phash2(Record, 1 bsl 32)
    catch Class:Reason -> {Class,Reason}
    end.
"#;

#[test]
fn repeated_native_record_fields_hash_like_pinned_otp() {
    let Some(otp_root) = support::otp_root() else {
        return;
    };
    let code_dir = support::tempdir("repeated-record-hash");
    let source = code_dir.join("dream_portable_hash_probe.erl");
    std::fs::write(&source, REPEATED_RECORD_PROBE).expect("write repeated record probe");
    let compilation = Command::new(otp_root.join("bin/erlc"))
        .arg("-o")
        .arg(&*code_dir)
        .arg(&source)
        .output()
        .expect("compile repeated record probe with pinned OTP");
    assert!(
        compilation.status.success(),
        "pinned erlc failed: {}",
        String::from_utf8_lossy(&compilation.stderr)
    );
    let oracle = run(&otp_root.join("bin/erl"), false, &otp_root, &code_dir);
    assert_eq!(
        oracle,
        "phash_record_dup_adjacent|badarg\n\
         phash_record_dup_reversed|badarg\n\
         phash_record_dup_interspersed|badarg\n\
         phash_record_dup_exported|badarg\n\
         phash_record_dup_multiplicity|badarg\n\
         phash_record_ordered|{true,1139827643}\n\
         phash_record_print_ordered|#m:r{dream_native_record_dup_f=1,dream_native_record_dup_g=2}\n\
         phash_record_reordered|{true,439528274}\n\
         phash_record_print_reordered|#m:r{dream_native_record_dup_f=1,dream_native_record_dup_g=2}\n\
         phash_record_three_local|{true,4077943028}\n\
         phash_record_print_three_local|#m:r{dream_native_record_dup_f=11,dream_native_record_dup_g=22,dream_native_record_dup_h=33}\n\
         phash_record_three_exported|{true,231549746}\n\
         phash_record_print_three_exported|#m:r{dream_native_record_dup_f=11,dream_native_record_dup_g=22,dream_native_record_dup_h=33}"
    );
    let dream = run(&support::dream_bin(), true, &otp_root, &code_dir);
    assert_eq!(dream, oracle);
}
