//! `erts_internal:ets_lookup_binary_info/2` and `erts_internal:ets_super_user/1`
//! (`erl_db.c`), the BIFs behind OTP's `erts_internal:ets_info_binary/1`, DREAM
//! vs pinned OTP.
//!
//! The binary descriptors of the objects under one key are compared by count,
//! sizes, distinct identities and type, as the `ets:info(Tab, binary)`
//! differential compares them: an identity is an address and a reference count
//! reflects each engine's own sharing. A super user reads and writes another
//! process's private and protected tables while owner-only operations stay
//! refused, the flag is per process and is cleared by `false`, and table and
//! argument errors carry OTP's `error_info`.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Large = list_to_binary(lists:duplicate(1000, 7)),
    Large2 = list_to_binary(lists:duplicate(300, 8)),
    [binary_case(Type, Large, Large2) || Type <- [set, bag, duplicate_bag, ordered_set]],
    t(lookup_binary_info_no_table, fun() -> erts_internal:ets_lookup_binary_info(nosuch_tab, k) end),
    t(lookup_binary_info_not_a_table, fun() -> erts_internal:ets_lookup_binary_info(1.0, k) end),
    Self = self(),
    Owner = spawn(fun() ->
                          Priv = ets:new(priv, [private]),
                          true = ets:insert(Priv, {k, Large}),
                          Prot = ets:new(prot, [protected]),
                          Self ! {tabs, Priv, Prot},
                          receive stop -> ok end
                  end),
    {Priv, Prot} = receive {tabs, P1, P2} -> {P1, P2} end,
    t(private_lookup_binary_info, fun() -> erts_internal:ets_lookup_binary_info(Priv, k) end),
    t(private_lookup, fun() -> ets:lookup(Priv, k) end),
    t(protected_insert, fun() -> ets:insert(Prot, {a, 1}) end),
    t(super_user_on, fun() -> erts_internal:ets_super_user(true) end),
    t(super_private_lookup_binary_info,
      fun() -> shape(erts_internal:ets_lookup_binary_info(Priv, k)) end),
    t(super_private_lookup, fun() -> [{k, B}] = ets:lookup(Priv, k), byte_size(B) end),
    t(super_protected_insert, fun() -> ets:insert(Prot, {a, 1}) end),
    t(super_protected_lookup, fun() -> ets:lookup(Prot, a) end),
    t(super_private_delete, fun() -> ets:delete(Priv, k) end),
    t(super_rename, fun() -> is_reference(ets:rename(Prot, prot2)) end),
    t(super_give_away, fun() -> ets:give_away(Prot, self(), x) end),
    t(super_setopts, fun() -> ets:setopts(Prot, {heir, none}) end),
    t(super_user_on_again, fun() -> erts_internal:ets_super_user(true) end),
    t(super_user_off, fun() -> erts_internal:ets_super_user(false) end),
    t(off_private_lookup, fun() -> ets:lookup(Priv, k) end),
    t(off_protected_insert, fun() -> ets:insert(Prot, {b, 1}) end),
    t(super_user_atom, fun() -> erts_internal:ets_super_user(yes) end),
    t(super_user_list, fun() -> erts_internal:ets_super_user([]) end),
    {Child, Mref} = spawn_monitor(fun() ->
                                          ok = erts_internal:ets_super_user(true),
                                          exit({done, ets:lookup(Prot, a)})
                                  end),
    receive {'DOWN', Mref, process, Child, Why} -> t(child_super_user, fun() -> Why end) end,
    t(not_shared_with_parent, fun() -> ets:insert(Prot, {c, 1}) end),
    Owner ! stop.

binary_case(Type, Large, Large2) ->
    Tab = ets:new(binary_info, [Type]),
    true = ets:insert(Tab, {k, Large, binary:part(Large, 1, 100), <<"small">>}),
    true = ets:insert(Tab, {k, Large2}),
    true = ets:insert(Tab, {other, Large2}),
    Name = atom_to_list(Type),
    t(list_to_atom("key_" ++ Name), fun() -> shape(erts_internal:ets_lookup_binary_info(Tab, k)) end),
    t(list_to_atom("missing_" ++ Name), fun() -> erts_internal:ets_lookup_binary_info(Tab, nokey) end),
    t(list_to_atom("other_" ++ Name),
      fun() -> shape(erts_internal:ets_lookup_binary_info(Tab, other)) end),
    true = ets:delete(Tab).

shape(Descriptors) ->
    Sizes = lists:sort([Size || {_Id, Size, _Refc} <- Descriptors]),
    Ids = lists:usort([Id || {Id, _Size, _Refc} <- Descriptors]),
    Types = lists:all(
              fun({Id, Size, Refc}) ->
                      is_integer(Id) andalso Id >= 0 andalso
                      is_integer(Size) andalso Size >= 0 andalso
                      is_integer(Refc) andalso Refc > 0
              end,
              Descriptors),
    {length(Descriptors), Sizes, length(Ids), Types}.

t(Label, F) ->
    R = try F() of
            V -> {ok, V}
        catch
            Class:Reason:Stack ->
                [{M, Fn, Args, Extra} | _] = Stack,
                {Class, Reason, {M, Fn, length(Args)}, proplists:get_value(error_info, Extra)}
        end,
    io:format("~s|~0p~n", [Label, R]).
"#;

#[test]
fn ets_lookup_binary_info_and_super_user_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        eprintln!("skip: requires the mise-pinned OTP");
        return;
    };
    let script = support::executable_tempfile("ets-binary-info-super-user", ".escript", PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    for expected in [
        "key_bag|{ok,{3,[300,1000,1000],2,true}}",
        "private_lookup|{error,badarg,{ets,lookup,2},#{cause => access,module => erl_stdlib_errors}}",
        "super_private_lookup|{ok,1000}",
        "super_give_away|{error,badarg,{ets,give_away,3},#{cause => not_owner,module => erl_stdlib_errors}}",
        "child_super_user|{ok,{done,[{a,1}]}}",
    ] {
        assert!(
            otp.iter().any(|line| line == expected),
            "pinned OTP baseline changed, missing {expected}: {otp_out}"
        );
    }
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    assert_result_lines_match(
        &result_lines(&dream_out),
        &otp,
        &dream_out,
        "ets super user",
    );
}
