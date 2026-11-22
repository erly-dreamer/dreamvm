//! Literal identity across `persistent_term` lookups, message passing, and ETS.
//!
//! OTP stores a persistent term in a literal area and returns that object from every
//! lookup (`erl_bif_persistent.c`). A local send shares literals instead of copying
//! them (`copy_shared_perform` without `copy_literals`, `erl_message.c`), so a
//! received literal is still the original object and `erts_debug:size_shared/1`
//! does not count it. ETS copies literals into its own storage (`db_store_term`,
//! `erl_db_util.c`), so a lookup returns an equal but distinct term.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, result_lines, run_dream_escript, run_otp_escript, tempdir};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
-mode(compile).
-export([spawned/2]).

main(_) ->
    Key = {?MODULE, identity},
    Value = {runtime, erlang:unique_integer([positive]), lists:seq(1, 3)},
    ok = persistent_term:put(Key, Value),
    A = persistent_term:get(Key),
    row(pt_repeat, erts_debug:same(A, persistent_term:get(Key))),
    row(pt_default, erts_debug:same(A, persistent_term:get(Key, missing))),
    row(pt_copied_from_put, erts_debug:same(A, Value)),
    {_, Listed} = lists:keyfind(Key, 1, persistent_term:get()),
    row(pt_snapshot_value, erts_debug:same(A, Listed)),
    row(pt_size_shared, erts_debug:size_shared(A)),
    Parent = self(),
    Child = spawn(fun() -> child(Parent, Key) end),
    Child ! {other_get, self()},
    receive {other_get, Same} -> row(pt_other_process, Same) end,
    Child ! {pt_sent, self(), A},
    receive {pt_sent, SameInChild, Echo} ->
        row(pt_sent_same_as_get, SameInChild),
        row(pt_echo_same, erts_debug:same(A, Echo))
    end,
    Lit = literal(),
    Child ! {lit_sent, self(), Lit},
    receive {lit_sent, LitSame, LitEcho, Sizes} ->
        row(lit_sent_same, LitSame),
        row(lit_echo_same, erts_debug:same(Lit, LitEcho)),
        {LitS, LitF, LitSh} = Sizes,
        row(lit_sizes, {LitS > 0, LitF > 0, LitSh})
    end,
    Self = self(),
    spawn(fun() -> Self ! {spawn_fun, erts_debug:same(Lit, literal())} end),
    receive {spawn_fun, FunSame} -> row(spawn_fun_lit, FunSame) end,
    spawn(?MODULE, spawned, [Self, Lit]),
    receive {spawn_mfa, MfaSame} -> row(spawn_mfa_lit, MfaSame) end,
    Mixed = {Lit, Lit, [erlang:unique_integer([positive]) | Lit]},
    LocalMixedSizes = sizes(Mixed),
    Child ! {mixed, self(), Mixed},
    receive {mixed, MixedSizes} ->
        row(mixed_sizes, {mixed_shape(MixedSizes), MixedSizes =:= LocalMixedSizes})
    end,
    row(mixed_local_sizes, mixed_shape(LocalMixedSizes)),
    Table = ets:new(?MODULE, [set]),
    true = ets:insert(Table, {pt, A}),
    true = ets:insert(Table, {lit, Lit}),
    [{pt, FromEts}] = ets:lookup(Table, pt),
    [{lit, LitFromEts}] = ets:lookup(Table, lit),
    row(ets_pt, {erts_debug:same(A, FromEts), A =:= FromEts}),
    row(ets_lit, {erts_debug:same(Lit, LitFromEts), Lit =:= LitFromEts}),
    EtsShared = erts_debug:size_shared(LitFromEts),
    row(ets_lit_size_shared, EtsShared > 0),
    Child ! stop,
    true = persistent_term:erase(Key),
    row(pt_after_erase, {A =:= Value, persistent_term:get(Key, missing)}).

child(Parent, Key) ->
    receive
        {other_get, From} ->
            From ! {other_get, erts_debug:same(persistent_term:get(Key), persistent_term:get(Key))},
            child(Parent, Key);
        {pt_sent, From, Received} ->
            From ! {pt_sent, erts_debug:same(Received, persistent_term:get(Key)), Received},
            child(Parent, Key);
        {lit_sent, From, Received} ->
            From ! {lit_sent, erts_debug:same(Received, literal()), Received, sizes(Received)},
            child(Parent, Key);
        {mixed, From, Received} ->
            From ! {mixed, sizes(Received)},
            child(Parent, Key);
        stop -> ok
    end.

spawned(Parent, Arg) -> Parent ! {spawn_mfa, erts_debug:same(Arg, literal())}.

literal() -> {module_literal, [1, 2, 3], <<"literal binary">>, #{a => 1}}.

sizes(Term) ->
    {erts_debug:size(Term), erts_debug:flat_size(Term), erts_debug:size_shared(Term)}.

mixed_shape({S, F, Sh}) ->
    {Sh, S > Sh, F > S}.

row(Tag, Value) -> io:format("~s|~0p~n", [Tag, Value]).
"#;

/// Rows that read a binding, a snapshot, or ETS within and across processes.
const STORAGE_ROWS: [&str; 11] = [
    "pt_repeat|true",
    "pt_default|true",
    "pt_copied_from_put|false",
    "pt_snapshot_value|true",
    "pt_size_shared|0",
    "pt_other_process|true",
    "mixed_local_sizes|{6,true,true}",
    "ets_pt|{false,true}",
    "ets_lit|{false,true}",
    "ets_lit_size_shared|true",
    "pt_after_erase|{true,missing}",
];

/// Rows that send a literal to another process and back, or spawn one with it.
const SEND_ROWS: [&str; 8] = [
    "pt_sent_same_as_get|true",
    "pt_echo_same|true",
    "lit_sent_same|true",
    "lit_echo_same|true",
    "lit_sizes|{true,true,0}",
    "spawn_fun_lit|true",
    "spawn_mfa_lit|true",
    "mixed_sizes|{{6,true,true},true}",
];

fn outputs() -> Option<(Vec<String>, Vec<String>)> {
    let otp = otp_root()?;
    let dir = tempdir("literal-identity");
    let script = dir.join("probe.escript");
    std::fs::write(&script, PROBE).expect("write literal identity probe");
    let oracle = result_lines(&run_otp_escript(&otp, &script, &[]));
    let dream = result_lines(&run_dream_escript(&otp, &script, &[]));
    Some((oracle, dream))
}

fn rows<'a>(lines: &'a [String], wanted: &[&str]) -> Vec<&'a str> {
    let tags: Vec<&str> = wanted
        .iter()
        .map(|row| row.split('|').next().unwrap())
        .collect();
    lines
        .iter()
        .map(String::as_str)
        .filter(|line| tags.contains(&line.split('|').next().unwrap_or("")))
        .collect()
}

#[test]
fn persistent_term_and_ets_literal_identity_match_otp() {
    let Some((oracle, dream)) = outputs() else {
        return;
    };
    assert_eq!(
        rows(&oracle, &STORAGE_ROWS),
        STORAGE_ROWS,
        "pinned OTP oracle drifted: {oracle:?}"
    );
    assert_eq!(
        rows(&dream, &STORAGE_ROWS),
        STORAGE_ROWS,
        "DREAM output: {dream:?}"
    );
}

#[test]
fn sent_literals_keep_identity_and_are_not_counted_like_otp() {
    let Some((oracle, dream)) = outputs() else {
        return;
    };
    assert_eq!(
        rows(&oracle, &SEND_ROWS),
        SEND_ROWS,
        "pinned OTP oracle drifted: {oracle:?}"
    );
    assert_eq!(
        rows(&dream, &SEND_ROWS),
        SEND_ROWS,
        "DREAM output: {dream:?}"
    );
}
